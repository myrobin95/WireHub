use crate::project_editor::FieldProtocol;
use crate::{mqtt_ui::MqttWorkspace, opcua_ui::OpcUaWorkspace, tag_table::TagTable, theme};
use anyhow::Result;
use gpui::{prelude::*, *};
use gpui_component::{
    ThemeMode,
    input::{InputEvent, InputState},
    menu::AppMenuBar,
    table::{TableEvent, TableState},
    tree::{TreeItem, TreeState},
};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::runtime::Handle;
use wirehub_core::*;
use wirehub_simulator::add_device;

#[derive(Clone, Copy)]
pub enum Command {
    New,
    Open,
    Save,
    SaveAs,
    Add,
    AddModbus,
    AddModbusRtu,
    AddSiemensS7,
    AddMitsubishiMc,
    AddCustomTcp,
    AddCustomSerial,
    AddAds,
    AddOpcUaClient,
    EditDevice,
    CopyDevice,
    RemoveDevice,
    AddTag,
    EditTag,
    RemoveTag,
    BrowseTags,
    ImportTags,
    Export,
    ImportProject,
    Overview,
    Diagnostics,
    CopyDiagnostics,
    Drivers,
    InstallPlugin,
    Toggle,
    RefreshDevice,
    DeviceScanMode,
    Theme,
    ToggleLog,
    ConfigureUa,
    ToggleUa,
    ConfigureMqtt,
    ToggleMqtt,
    OpenUaCertificates,
    TrustUaCertificate,
    OpenUaClientCertificates,
    TrustUaServerCertificate,
    Close,
    EditWrite,
    ConfirmWrite,
    CancelWrite,
}

pub struct WriteDraft {
    pub error: Option<String>,
}

pub struct Workspace {
    pub project: Project,
    pub selected_device: String,
    pub selected_tag: String,
    pub snapshot: Arc<DeviceSnapshot>,
    pub trend: VecDeque<(SystemTime, f64)>,
    pub events: VecDeque<(SystemTime, String)>,
    pub acquisition: Option<Acquisition>,
    pub dark: bool,
    pub show_log: bool,
    pub menu_bar: Entity<AppMenuBar>,
    pub focus: FocusHandle,
    pub ua: OpcUaWorkspace,
    pub mqtt: MqttWorkspace,
    pub plugin_faults: Vec<String>,
    pub dirty: bool,
    pub busy: bool,
    pub path: Option<PathBuf>,
    pub write_draft: Option<WriteDraft>,
    pub write_input: Entity<InputState>,
    pub tag_filter: Entity<InputState>,
    pub devices: Entity<TreeState>,
    pub tag_table: Entity<TableState<TagTable>>,
    pub write_pending: bool,
    pub(crate) runtime: Handle,
    pub(crate) registry: DriverRegistry,
}

impl Workspace {
    pub fn new(
        runtime: Handle,
        registry: DriverRegistry,
        plugin_faults: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut project = Project::empty("模拟采集项目");
        let selected_device = add_device(&mut project);
        let mut view = Self {
            project,
            selected_device: String::new(),
            selected_tag: String::new(),
            snapshot: Arc::default(),
            trend: VecDeque::new(),
            events: VecDeque::new(),
            acquisition: None,
            dark: false,
            show_log: true,
            menu_bar: AppMenuBar::new(window, cx),
            focus: cx.focus_handle(),
            ua: OpcUaWorkspace::default(),
            mqtt: MqttWorkspace::default(),
            plugin_faults,
            dirty: false,
            busy: false,
            path: None,
            write_draft: None,
            write_input: cx
                .new(|cx| InputState::new(window, cx).validate(|text, _| text.len() <= 64)),
            tag_filter: cx.new(|cx| InputState::new(window, cx).placeholder("按名称或地址筛选")),
            devices: cx.new(|cx| TreeState::new(cx)),
            tag_table: {
                let workspace = cx.weak_entity();
                cx.new(|cx| TableState::new(TagTable::new(workspace), window, cx))
            },
            write_pending: false,
            runtime,
            registry,
        };
        view.focus.focus(window);
        view.select_device(selected_device, cx);
        view.sync_tree(cx);
        view.start(cx);
        cx.observe(&view.devices, |workspace, tree, cx| {
            let device = tree
                .read(cx)
                .selected_entry()
                .filter(|entry| entry.depth() == 1)
                .map(|entry| entry.item().id.to_string());
            if let Some(device) = device
                && workspace.selected_device != device
            {
                workspace.select_device(device, cx);
                workspace.refresh(cx);
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&view.tag_table, |workspace, table, event, cx| {
            if let TableEvent::SelectRow(row) = *event {
                let tag = table.read(cx).delegate().tag_id(row).map(str::to_owned);
                if let Some(tag) = tag
                    && workspace.selected_tag != tag
                {
                    workspace.select_tag(tag);
                    cx.notify();
                }
            }
        })
        .detach();
        cx.subscribe(&view.tag_filter, |workspace, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                let text = input.read(cx).value();
                let tag = workspace
                    .tag_table
                    .update(cx, |table, cx| {
                        table.delegate_mut().set_filter(&text);
                        let selected = table
                            .delegate()
                            .row_for(&workspace.selected_tag)
                            .unwrap_or(0);
                        let id = table.delegate().tag_id(selected).map(str::to_owned);
                        if id.is_some() {
                            table.set_selected_row(selected, cx);
                        } else {
                            table.clear_selection(cx);
                        }
                        cx.notify();
                        id
                    })
                    .unwrap_or_default();
                if workspace.selected_tag != tag {
                    workspace.select_tag(tag);
                }
                cx.notify();
            }
        })
        .detach();
        cx.subscribe_in(
            &view.write_input,
            window,
            |workspace, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    workspace.command(Command::ConfirmWrite, window, cx)
                }
                InputEvent::Change => {
                    if let Some(draft) = &mut workspace.write_draft {
                        draft.error = None;
                        cx.notify();
                    }
                }
                _ => {}
            },
        )
        .detach();
        let entity = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            entity
                .update(cx, |view, cx| {
                    if view.busy {
                        return false;
                    }
                    if view.dirty {
                        view.command(Command::Close, window, cx);
                        return false;
                    }
                    true
                })
                .unwrap_or(true)
        });
        cx.spawn(async move |entity, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                if entity.update(cx, |view, cx| view.refresh(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        view
    }

    pub fn device(&self) -> Option<&Device> {
        self.device_and_channel().map(|(device, _)| device)
    }

    pub(crate) fn device_and_channel(&self) -> Option<(&Device, &Channel)> {
        self.project.channels.iter().find_map(|channel| {
            channel
                .devices
                .iter()
                .find(|device| device.id == self.selected_device)
                .map(|device| (device, channel))
        })
    }

    pub fn tag(&self) -> Option<&Tag> {
        self.device()?
            .tags()
            .find(|tag| tag.id == self.selected_tag)
    }

    fn select_device(&mut self, id: String, cx: &mut Context<Self>) {
        self.write_draft = None;
        let preferred = (id == self.selected_device).then(|| self.selected_tag.clone());
        self.selected_device = id;
        self.snapshot = self
            .acquisition
            .as_ref()
            .and_then(|engine| engine.snapshot(&self.selected_device))
            .map(Arc::new)
            .unwrap_or_default();
        self.trend.clear();
        let device = self.device();
        self.selected_tag = self.tag_table.update(cx, |table, cx| {
            table.delegate_mut().set_device(device);
            table.delegate_mut().update_samples(self.snapshot.clone());
            table.refresh(cx);
            let row = preferred
                .as_deref()
                .and_then(|tag| table.delegate().row_for(tag))
                .unwrap_or(0);
            let selected = table.delegate().tag_id(row).map(str::to_owned);
            if selected.is_some() {
                table.set_selected_row(row, cx);
            } else {
                table.clear_selection(cx);
            }
            cx.notify();
            selected.unwrap_or_default()
        });
        self.record_point();
    }

    fn sync_tree(&self, cx: &mut Context<Self>) {
        let mut selected = None;
        let mut row = 0;
        let branches: Vec<_> = self
            .project
            .channels
            .iter()
            .enumerate()
            .map(|(index, channel)| {
                row += 1;
                let devices = channel.devices.iter().map(|device| {
                    if device.id == self.selected_device {
                        selected = Some(row);
                    }
                    row += 1;
                    TreeItem::new(device.id.clone(), device.name.clone())
                });
                TreeItem::new(format!("channel-{index}"), channel.name.clone())
                    .expanded(true)
                    .children(devices)
            })
            .collect();
        self.devices.update(cx, |tree, cx| {
            tree.set_items(branches, cx);
            tree.set_selected_index(selected, cx);
        });
    }

    fn sync_samples(&self, cx: &mut Context<Self>) {
        self.tag_table.update(cx, |table, cx| {
            table.delegate_mut().update_samples(self.snapshot.clone());
            cx.notify();
        });
    }

    pub fn select_tag(&mut self, id: String) {
        self.write_draft = None;
        self.selected_tag = id;
        self.trend.clear();
        self.record_point();
    }

    pub(crate) fn select_visible_tag(&mut self, id: String, cx: &mut Context<Self>) -> bool {
        let Some(row) = self.tag_table.read(cx).delegate().row_for(&id) else {
            return false;
        };
        self.tag_table
            .update(cx, |table, cx| table.set_selected_row(row, cx));
        if self.selected_tag != id {
            self.select_tag(id);
        }
        true
    }

    pub(crate) fn select_context_device(
        &mut self,
        id: &str,
        tree_row: Option<usize>,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(row) = tree_row {
            let matches = self.devices.update(cx, |tree, cx| {
                let previous_selection = tree.selected_index();
                tree.set_selected_index(Some(row), cx);
                let matches = tree
                    .selected_entry()
                    .is_some_and(|entry| entry.depth() == 1 && entry.item().id.as_ref() == id);
                if !matches {
                    tree.set_selected_index(previous_selection, cx);
                }
                matches
            });
            if !matches {
                return false;
            }
        } else if self.selected_device != id {
            return false;
        }
        if self.selected_device != id {
            self.select_device(id.to_owned(), cx);
        }
        true
    }

    fn record_point(&mut self) {
        let Some(sample) = self.snapshot.samples.get(&self.selected_tag) else {
            return;
        };
        if sample.quality != Quality::Good {
            self.trend.clear();
            return;
        }
        if self
            .trend
            .back()
            .is_some_and(|(t, _)| *t == sample.server_timestamp)
        {
            return;
        }
        let value = match &sample.value {
            Some(Value::Double(value)) => *value,
            Some(Value::Float(value)) => f64::from(*value),
            Some(Value::Int16(value)) => f64::from(*value),
            Some(Value::UInt16(value)) => f64::from(*value),
            Some(Value::Int32(value)) => f64::from(*value),
            Some(Value::UInt32(value)) => f64::from(*value),
            Some(Value::Int64(value)) => *value as f64,
            Some(Value::UInt64(value)) => *value as f64,
            Some(Value::Bool(value)) => f64::from(u8::from(*value)),
            _ => return,
        };
        if self.trend.len() == 60 {
            self.trend.pop_front();
        }
        self.trend.push_back((sample.server_timestamp, value));
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.ua_closed(cx);
        self.refresh_mqtt_status(cx);
        let Some(next) = self
            .acquisition
            .as_mut()
            .and_then(|engine| engine.changed_snapshot(&self.selected_device))
        else {
            return;
        };
        if !next.connected {
            self.write_draft = None;
        }
        if next.message != self.snapshot.message && !next.message.is_empty() {
            self.log(format!("{} · {}", self.selected_device, next.message));
        }
        self.snapshot = Arc::new(next);
        self.sync_samples(cx);
        self.record_point();
        cx.notify();
    }

    pub(crate) fn log(&mut self, message: impl Into<String>) {
        let message = message.into();
        tracing::info!(%message);
        if self.events.len() == 32 {
            self.events.pop_back();
        }
        self.events.push_front((SystemTime::now(), message));
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.snapshot = Arc::default();
        self.sync_samples(cx);
        self.trend.clear();
        match Acquisition::start(&self.runtime, &self.project, &self.registry) {
            Ok(engine) => {
                self.acquisition = Some(engine);
                self.ua.sync(self.acquisition.as_ref());
                self.log("采集已启动");
            }
            Err(error) => {
                self.acquisition = None;
                self.log(format!("启动失败 · {error:#}"));
            }
        }
    }

    fn replace_project(&mut self, project: Project, path: Option<PathBuf>, cx: &mut Context<Self>) {
        self.acquisition = None;
        self.ua.sync(None);
        self.ua = OpcUaWorkspace::default();
        self.mqtt = MqttWorkspace::default();
        self.project = project;
        self.path = path;
        self.dirty = false;
        self.events.clear();
        let first = self
            .project
            .channels
            .iter()
            .flat_map(|channel| &channel.devices)
            .next();
        self.select_device(
            first.map(|device| device.id.clone()).unwrap_or_default(),
            cx,
        );
        self.sync_tree(cx);
        if self.device().is_some() {
            self.start(cx);
        }
        self.log("项目已就绪");
    }

    pub(crate) fn apply_project_edit(
        &mut self,
        project: Project,
        replaced: &[String],
        selected: Option<String>,
        message: &str,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        project.validate(&self.registry)?;
        self.ua_project_changed();
        self.stop_mqtt("项目配置已变化，MQTT 发布已停止");
        if let Some(engine) = &mut self.acquisition {
            for device in replaced {
                engine.detach(device);
            }
            engine.attach_new_devices(&self.runtime, &project, &self.registry)?;
        }
        self.project = project;
        self.dirty = true;
        self.select_device(selected.unwrap_or_else(|| self.selected_device.clone()), cx);
        self.sync_tree(cx);
        self.ua.sync(self.acquisition.as_ref());
        self.log(message);
        cx.notify();
        Ok(())
    }

    pub fn command(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy
            || (self.write_pending
                && matches!(
                    command,
                    Command::New
                        | Command::Open
                        | Command::ImportProject
                        | Command::AddModbus
                        | Command::AddModbusRtu
                        | Command::AddSiemensS7
                        | Command::AddMitsubishiMc
                        | Command::AddCustomTcp
                        | Command::AddCustomSerial
                        | Command::AddAds
                        | Command::AddOpcUaClient
                        | Command::EditDevice
                        | Command::CopyDevice
                        | Command::RemoveDevice
                        | Command::DeviceScanMode
                        | Command::AddTag
                        | Command::EditTag
                        | Command::RemoveTag
                        | Command::BrowseTags
                        | Command::ImportTags
                ))
        {
            return;
        }
        if self.dirty
            && matches!(
                command,
                Command::New | Command::Open | Command::ImportProject | Command::Close
            )
        {
            self.busy = true;
            let answer = window.prompt(
                PromptLevel::Warning,
                "当前项目有未保存的更改",
                Some("请选择如何处理当前项目的更改。"),
                &["取消", "保存并继续", "放弃更改并继续"],
                cx,
            );
            let window_handle = window.window_handle();
            cx.spawn(async move |entity, cx| {
                let choice = answer.await;
                let _ = window_handle.update(cx, |_, window, cx| {
                    let _ = entity.update(cx, |view, cx| {
                        view.busy = false;
                        match choice {
                            Ok(1) => view.save(Command::Save, Some((command, window_handle)), cx),
                            Ok(2) => view.execute(command, window, cx),
                            _ => {}
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        } else {
            self.execute(command, window, cx);
        }
        cx.notify();
    }

    fn execute(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            Command::New => self.replace_project(Project::empty("未命名项目"), None, cx),
            Command::Open => self.open(false, window, cx),
            Command::ImportProject => self.open(true, window, cx),
            Command::Overview => self.show_overview(window, cx),
            Command::Diagnostics => self.show_diagnostics(window, cx),
            Command::CopyDiagnostics => self.copy_diagnostics(cx),
            Command::Save | Command::SaveAs | Command::Export => self.save(command, None, cx),
            Command::Add => {
                self.ua_project_changed();
                self.stop_mqtt("项目配置已变化，MQTT 发布已停止");
                let id = add_device(&mut self.project);
                self.select_device(id.clone(), cx);
                self.sync_tree(cx);
                self.dirty = true;
                if let Some(engine) = &mut self.acquisition {
                    if let Err(error) =
                        engine.attach_new_devices(&self.runtime, &self.project, &self.registry)
                    {
                        self.log(format!("设备启动失败 · {error:#}"));
                    }
                } else {
                    self.start(cx);
                }
                self.log(format!("已添加模拟设备 · {id}"));
            }
            Command::Toggle if self.acquisition.is_some() => {
                self.stop_mqtt("采集已停止，MQTT 发布已停止");
                self.ua.sync(None);
                self.acquisition = None;
                self.write_draft = None;
                let snapshot = Arc::make_mut(&mut self.snapshot);
                snapshot.connected = false;
                for sample in snapshot.samples.values_mut() {
                    sample.quality = Quality::Uncertain;
                    sample.status = StatusCode::Stopped;
                }
                self.sync_samples(cx);
                self.log("采集已停止");
            }
            Command::Toggle if self.device().is_some() => self.start(cx),
            Command::Toggle => self.log("请先添加模拟设备"),
            Command::RefreshDevice => self.refresh_device(cx),
            Command::DeviceScanMode => self.configure_device_scan_mode(window, cx),
            Command::AddModbus => self.add_field_device(FieldProtocol::Modbus, window, cx),
            Command::AddModbusRtu => self.add_field_device(FieldProtocol::ModbusRtu, window, cx),
            Command::AddSiemensS7 => self.add_field_device(FieldProtocol::SiemensS7, window, cx),
            Command::AddMitsubishiMc => {
                self.add_field_device(FieldProtocol::MitsubishiMc, window, cx)
            }
            Command::AddCustomTcp => self.add_field_device(FieldProtocol::CustomTcp, window, cx),
            Command::AddCustomSerial => {
                self.add_field_device(FieldProtocol::CustomSerial, window, cx)
            }
            Command::AddAds => self.add_field_device(FieldProtocol::Ads, window, cx),
            Command::AddOpcUaClient => self.add_field_device(FieldProtocol::OpcUa, window, cx),
            Command::EditDevice => self.edit_field_device(window, cx),
            Command::CopyDevice => self.copy_field_device(window, cx),
            Command::RemoveDevice => self.remove_device(window, cx),
            Command::AddTag => self.add_tag_dialog(None, window, cx),
            Command::EditTag => self.edit_tag_dialog(window, cx),
            Command::RemoveTag => self.remove_tag(window, cx),
            Command::BrowseTags => self.browse_tags(window, cx),
            Command::ImportTags => self.import_tags(window, cx),
            Command::Drivers => self.show_plugins(window, cx),
            Command::InstallPlugin => self.install_plugin(window, cx),
            Command::ConfigureUa => self.configure_ua(window, cx),
            Command::ToggleUa => self.toggle_ua(window, cx),
            Command::ConfigureMqtt => self.configure_mqtt(window, cx),
            Command::ToggleMqtt => self.toggle_mqtt(window, cx),
            Command::OpenUaCertificates => self.show_ua_certificates(false, cx),
            Command::TrustUaCertificate => self.trust_ua_certificate(false, cx),
            Command::OpenUaClientCertificates => self.show_ua_certificates(true, cx),
            Command::TrustUaServerCertificate => self.trust_ua_certificate(true, cx),
            Command::ToggleLog => self.show_log = !self.show_log,
            Command::Theme => {
                self.dark = !self.dark;
                let mode = if self.dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                };
                theme::apply(mode, Some(window), cx);
            }
            Command::EditWrite if self.can_write() => {
                self.write_draft = Some(WriteDraft { error: None });
                self.write_input.update(cx, |input, cx| {
                    input.set_value("", window, cx);
                    input.focus(window, cx);
                });
            }
            Command::EditWrite => {}
            Command::CancelWrite => self.write_draft = None,
            Command::ConfirmWrite => self.confirm_write(window, cx),
            Command::Close => window.remove_window(),
        }
    }

    fn refresh_device(&mut self, cx: &mut Context<Self>) {
        let Some(device) = self.device() else {
            self.log("请先选择要刷新的设备");
            return;
        };
        let name = device.name.clone();
        let request = self
            .acquisition
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("请先启动采集"))
            .and_then(|engine| engine.refresh(&device.id));
        let reply = match request {
            Ok(reply) => reply,
            Err(error) => {
                self.log(format!("刷新请求未下发 · {name} · {error:#}"));
                return;
            }
        };
        self.log(format!("已请求刷新 · {name}"));
        cx.spawn(async move |workspace, cx| {
            let message = match reply.await {
                Ok(Ok(report)) => format!(
                    "设备刷新完成 · {name} · {} 点 · 正常 {} · 不确定 {} · 异常 {}",
                    report.requested, report.good, report.uncertain, report.bad
                ),
                Ok(Err(error)) => format!("设备刷新失败 · {name} · {error:#}"),
                Err(_) => format!("设备刷新已中断 · {name}"),
            };
            let _ = workspace.update(cx, |view, cx| {
                view.log(message);
                cx.notify();
            });
        })
        .detach();
    }

    fn configure_device_scan_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(device) = self.device() else {
            self.log("请先选择要配置的设备");
            return;
        };
        let id = device.id.clone();
        let current = if device.scan_mode.is_periodic() {
            "周期采集"
        } else {
            "仅按需采集"
        };
        let detail = format!(
            "{}当前使用{current}。仅按需采集时，可选「采集 → 立即刷新当前设备」读取全部 Tag。",
            device.name
        );
        let answer = window.prompt(
            PromptLevel::Info,
            "当前设备采集模式",
            Some(&detail),
            &["取消", "周期采集", "仅按需采集"],
            cx,
        );
        self.busy = true;
        cx.spawn(async move |workspace, cx| {
            let choice = answer.await;
            let _ = workspace.update(cx, |view, cx| {
                view.busy = false;
                match choice {
                    Ok(1) => view.set_device_scan_mode(&id, ScanMode::Periodic, cx),
                    Ok(2) => view.set_device_scan_mode(&id, ScanMode::DemandOnly, cx),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_device_scan_mode(&mut self, id: &str, mode: ScanMode, cx: &mut Context<Self>) {
        let mut project = self.project.clone();
        let Some(device) = project
            .channels
            .iter_mut()
            .flat_map(|channel| &mut channel.devices)
            .find(|device| device.id == id)
        else {
            return;
        };
        if device.scan_mode == mode {
            return;
        }
        device.scan_mode = mode;
        let mode = if mode.is_periodic() {
            "周期采集"
        } else {
            "仅按需采集"
        };
        let message = format!("设备采集模式已更新 · {} · {mode}", device.name);
        if let Err(error) = project.validate(&self.registry) {
            self.log(format!("设置采集模式失败 · {error:#}"));
            return;
        }
        if let Some(engine) = &mut self.acquisition {
            engine.detach(id);
            if let Err(error) = engine.attach_new_devices(&self.runtime, &project, &self.registry) {
                self.log(format!("设备重启失败 · {error:#}"));
            }
        }
        self.project = project;
        self.dirty = true;
        // The published node definitions are unchanged. Only the device's live cache is replaced.
        self.ua.sync(self.acquisition.as_ref());
        self.stop_mqtt("设备采集会话已更新，MQTT 发布已停止");
        self.select_device(self.selected_device.clone(), cx);
        self.log(message);
    }

    fn copy_diagnostics(&mut self, cx: &mut Context<Self>) {
        let mut lines = vec![format!("项目：{}", self.project.name)];
        for (time, message) in &self.events {
            lines.push(format!(
                "{} · {message}",
                crate::log_time::local_timestamp(*time)
            ));
        }
        cx.write_to_clipboard(ClipboardItem::new_string(lines.join("\r\n")));
        self.log("运行日志已复制");
    }

    fn show_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_component::WindowExt;
        let mut devices = 0;
        let mut tags = 0;
        let mut online = 0;
        for device in self
            .project
            .channels
            .iter()
            .flat_map(|channel| &channel.devices)
        {
            devices += 1;
            tags += device.tags().count();
            if self
                .acquisition
                .as_ref()
                .is_some_and(|engine| engine.is_connected(&device.id))
            {
                online += 1;
            }
        }
        let items = [
            self.project.name.clone(),
            format!(
                "{} 个通道 · {devices} 台设备 · {tags} 个 Tag",
                self.project.channels.len()
            ),
            format!("在线 {online} 台 · 未连接或停止 {} 台", devices - online),
            self.ua
                .url()
                .map_or("OPC UA 已停止".into(), |url| format!("OPC UA · {url}")),
        ];
        window.open_dialog(cx, move |dialog, _, _| {
            dialog.title("项目概览").alert().child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(7.))
                    .children(items.iter().cloned().map(|item| div().child(item))),
            )
        });
    }

    pub fn can_write(&self) -> bool {
        self.tag().is_some_and(|tag| self.can_write_tag(tag))
    }

    pub(crate) fn can_write_tag(&self, tag: &Tag) -> bool {
        !self.write_pending
            && !self.busy
            && self.snapshot.connected
            && tag.access == Access::ReadWrite
            && self
                .snapshot
                .samples
                .get(&tag.id)
                .is_some_and(|sample| sample.quality == Quality::Good)
    }

    fn confirm_write(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_write() {
            return;
        }
        let (Some(tag), Some(device), Some(_)) =
            (self.tag(), self.device(), self.write_draft.as_ref())
        else {
            return;
        };
        let input = self.write_input.read(cx).value();
        let parsed = Value::parse_scalar(tag.published_data_type(), &input).and_then(|value| {
            let preview = if tag.scaling.is_some() {
                Some(tag.device_write_value(value.clone())?)
            } else {
                None
            };
            Ok((value, preview))
        });
        let (value, raw_preview) = match parsed {
            Ok(parsed) => parsed,
            Err(error) => {
                if let Some(draft) = &mut self.write_draft {
                    draft.error = Some(format!("输入无效 · {error}"));
                }
                return;
            }
        };
        let target = format!("{} / {} ({})", device.name, tag.name, tag.address);
        let device_id = device.id.clone();
        let tag_id = tag.id.clone();
        let detail = if let Some(raw) = raw_preview {
            format!(
                "{target}\n工程量 · {input} {}\n设备原始值 · {raw:?}",
                tag.unit
            )
        } else {
            format!("{target}\n写入值 · {input}")
        };
        self.busy = true;
        let confirmation = window.prompt(
            PromptLevel::Warning,
            "确认写入现场设备",
            Some(&detail),
            &["取消", "写入"],
            cx,
        );
        cx.spawn(async move |entity, cx| {
            let approved = confirmation.await == Ok(1);
            let request = entity.update(cx, |view, cx| {
                view.busy = false;
                if !approved {
                    cx.notify();
                    return None;
                }
                view.write_draft = None;
                let result = view
                    .acquisition
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("采集已停止"))
                    .and_then(|engine| engine.write(&device_id, &tag_id, value));
                let request = match result {
                    Ok(request) => {
                        view.write_pending = true;
                        view.log(format!("已排队 · {target}"));
                        Some(request)
                    }
                    Err(error) => {
                        view.log(format!("未下发 · {target} · {error:#}"));
                        None
                    }
                };
                cx.notify();
                request
            });
            let Ok(Some(request)) = request else {
                return;
            };
            let outcome = request
                .await
                .unwrap_or_else(|_| WriteOutcome::Unknown("会话结束，未收到设备回执".into()));
            let _ = entity.update(cx, |view, cx| {
                view.write_pending = false;
                let result = match outcome {
                    WriteOutcome::Confirmed => "设备已确认".into(),
                    WriteOutcome::Rejected(reason) => format!("设备拒绝 · {reason}"),
                    WriteOutcome::NotSent(reason) | WriteOutcome::InvalidValue(reason) => {
                        format!("未下发 · {reason}")
                    }
                    WriteOutcome::Unknown(reason) => format!("执行结果未知 · {reason}"),
                };
                view.log(format!("{target} · {result}"));
                cx.notify();
            });
        })
        .detach();
    }

    fn open(&mut self, import: bool, window: &Window, cx: &mut Context<Self>) {
        self.busy = true;
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(if import {
                "导入 WireHub 项目".into()
            } else {
                "打开 WireHub 项目".into()
            }),
        });
        let registry = self.registry.clone();
        let window = window.window_handle();
        cx.spawn(async move |entity, cx| {
            let loaded: Result<_> = async {
                let Some(path) = picker.await??.and_then(|list| list.into_iter().next()) else {
                    return Ok(None);
                };
                cx.background_executor()
                    .spawn(async move { Ok(Some((Project::load(&path, &registry)?, path))) })
                    .await
            }
            .await;
            if let Ok(Some((project, path))) = loaded.as_ref()
                && import
            {
                let _ = window.update(cx, |_, window, cx| {
                    let _ = entity.update(cx, |view, cx| {
                        view.busy = false;
                        view.preview_import(project.clone(), path.clone(), window, cx);
                        cx.notify();
                    });
                });
                return;
            }
            let _ = entity.update(cx, |view, cx| {
                view.busy = false;
                match loaded {
                    Ok(Some((project, path))) => view.replace_project(project, Some(path), cx),
                    Ok(None) => {}
                    Err(error) => view.log(format!("打开失败 · {error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn preview_import(
        &self,
        project: Project,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui_component::WindowExt;

        let devices: Vec<_> = project
            .channels
            .iter()
            .flat_map(|channel| &channel.devices)
            .collect();
        let tags = devices
            .iter()
            .map(|device| device.tags().count())
            .sum::<usize>();
        let summary = format!(
            "{} · {} 个通道 · {} 台设备 · {tags} 个 Tag",
            project.name,
            project.channels.len(),
            devices.len()
        );
        let source = path.display().to_string();
        let owner = cx.weak_entity();
        let project = Arc::new(project);
        window.open_dialog(cx, move |dialog, _, _| {
            let owner = owner.clone();
            let project = project.clone();
            let source_for_log = source.clone();
            dialog
                .title("导入为独立项目")
                .confirm()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(summary.clone())
                        .child(source.clone())
                        .child("导入后可选择保存位置，并使用新的 OPC UA 命名空间。"),
                )
                .on_ok(move |_, _, cx| {
                    owner
                        .update(cx, |view, cx| {
                            let mut project = (*project).clone();
                            if let Some(config) = &mut project.opc_ua {
                                config.namespace_id = uuid::Uuid::new_v4();
                            }
                            if let Some(config) = &mut project.mqtt {
                                config.enabled = false;
                            }
                            view.replace_project(project, None, cx);
                            view.dirty = true;
                            view.log(format!("已导入为独立项目 · {source_for_log}"));
                            cx.notify();
                        })
                        .is_ok()
                })
        });
    }

    fn save(
        &mut self,
        command: Command,
        follow_up: Option<(Command, AnyWindowHandle)>,
        cx: &mut Context<Self>,
    ) {
        let export = matches!(command, Command::Export);
        self.busy = true;
        let current = self
            .path
            .clone()
            .filter(|_| matches!(command, Command::Save));
        let picker = current.is_none().then(|| {
            let directory = self
                .path
                .as_ref()
                .and_then(|p| p.parent())
                .map(PathBuf::from)
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_default();
            cx.prompt_for_new_path(
                &directory,
                Some(if export {
                    "项目-导出.wirehub.json"
                } else {
                    "项目.wirehub.json"
                }),
            )
        });
        let project = self.project.clone();
        let registry = self.registry.clone();
        cx.spawn(async move |entity, cx| {
            let saved: Result<_> = async {
                let destination = match picker {
                    Some(dialog) => dialog.await??,
                    None => current,
                };
                let Some(path) = destination else {
                    return Ok(None);
                };
                cx.background_executor()
                    .spawn(async move {
                        project.save(&path, &registry)?;
                        Ok(Some(path))
                    })
                    .await
            }
            .await;
            let completed = entity.update(cx, |view, cx| {
                view.busy = false;
                let succeeded = matches!(saved, Ok(Some(_)));
                match saved {
                    Ok(Some(path)) => {
                        if export {
                            view.log(format!("已导出 · {}", path.display()));
                        } else {
                            view.log(format!("已保存 · {}", path.display()));
                            view.path = Some(path);
                            view.dirty = false;
                        }
                    }
                    Ok(None) => {}
                    Err(error) => view.log(format!("保存失败 · {error:#}")),
                }
                cx.notify();
                succeeded
            });
            if matches!(completed, Ok(true))
                && let Some((next, window)) = follow_up
            {
                let _ = window.update(cx, |_, window, cx| {
                    let _ = entity.update(cx, |view, cx| {
                        view.execute(next, window, cx);
                        cx.notify();
                    });
                });
            }
        })
        .detach();
    }
}
