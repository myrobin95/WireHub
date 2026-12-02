use crate::{
    project_editor::FieldProtocol,
    workspace::{Command, Workspace},
};
use gpui::{App, ClipboardItem, Context, WeakEntity, Window};
use gpui_component::{
    WindowExt,
    menu::{PopupMenu, PopupMenuItem},
};
use wirehub_core::{Channel, Device, Project, Tag};

#[derive(Clone)]
enum ContextTarget {
    Workspace,
    Device { id: String, tree_row: Option<usize> },
    Tag { device_id: String, id: String },
}

impl ContextTarget {
    fn tag(device_id: &str, id: &str) -> Self {
        Self::Tag {
            device_id: device_id.to_owned(),
            id: id.to_owned(),
        }
    }

    fn find_device<'a>(&self, project: &'a Project) -> Option<(&'a Device, &'a Channel)> {
        let device_id = match self {
            Self::Workspace => return None,
            Self::Device { id, .. } | Self::Tag { device_id: id, .. } => id,
        };
        project.channels.iter().find_map(|channel| {
            channel
                .devices
                .iter()
                .find(|device| device.id == *device_id)
                .map(|device| (device, channel))
        })
    }

    fn find_tag<'a>(&self, project: &'a Project) -> Option<&'a Tag> {
        let Self::Tag { id, .. } = self else {
            return None;
        };
        self.find_device(project)?
            .0
            .tags()
            .find(|tag| tag.id == *id)
    }
}

#[derive(Clone, Copy)]
enum ContextAction {
    Run(Command),
    CopyAddress,
    CopyValue,
}

#[derive(Clone)]
pub(crate) struct ContextActions {
    owner: WeakEntity<Workspace>,
    target: ContextTarget,
}

impl ContextActions {
    pub(crate) fn workspace(owner: WeakEntity<Workspace>) -> Self {
        Self {
            owner,
            target: ContextTarget::Workspace,
        }
    }

    pub(crate) fn device(owner: WeakEntity<Workspace>, id: &str, tree_row: Option<usize>) -> Self {
        Self {
            owner,
            target: ContextTarget::Device {
                id: id.to_owned(),
                tree_row,
            },
        }
    }

    pub(crate) fn tag(owner: WeakEntity<Workspace>, device_id: &str, id: &str) -> Self {
        Self {
            owner,
            target: ContextTarget::tag(device_id, id),
        }
    }

    pub(crate) fn explorer_menu(
        &self,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        if !self.available(cx) {
            return menu;
        }
        let actions = self.clone();
        menu.submenu("添加设备", window, cx, move |menu, _, _| {
            [
                ("模拟设备", Command::Add),
                ("Modbus TCP…", Command::AddModbus),
                ("Modbus RTU…", Command::AddModbusRtu),
                ("Siemens S7…", Command::AddSiemensS7),
                ("Mitsubishi MC…", Command::AddMitsubishiMc),
                ("Beckhoff ADS…", Command::AddAds),
                ("OPC UA Client…", Command::AddOpcUaClient),
                ("自定义 TCP/IP…", Command::AddCustomTcp),
                ("自定义串口…", Command::AddCustomSerial),
            ]
            .into_iter()
            .fold(menu, |menu, (label, command)| {
                menu.item(actions.command_item(label, command, true))
            })
        })
        .item(self.command_item("项目概览…", Command::Overview, true))
    }

    pub(crate) fn device_menu(&self, menu: PopupMenu, cx: &App) -> PopupMenu {
        let Some(owner) = self.owner.upgrade() else {
            return menu;
        };
        let workspace = owner.read(cx);
        let Some((_, channel)) = self.target.find_device(&workspace.project) else {
            return menu;
        };
        if workspace.busy || workspace.write_pending {
            return menu;
        }
        let editable = FieldProtocol::from_driver(&channel.driver).is_some();
        menu.item(self.command_item(
            "立即刷新设备",
            Command::RefreshDevice,
            workspace.acquisition.is_some(),
        ))
        .item(self.command_item("采集模式…", Command::DeviceScanMode, true))
        .item(self.command_item("通信诊断…", Command::Diagnostics, true))
        .separator()
        .item(self.command_item("添加 Tag…", Command::AddTag, true))
        .item(self.command_item("从点表文件导入…", Command::ImportTags, true))
        .separator()
        .item(self.command_item("编辑设备…", Command::EditDevice, editable))
        .item(self.command_item("复制设备配置…", Command::CopyDevice, editable))
        .item(self.item("复制设备地址", ContextAction::CopyAddress, true))
        .item(self.command_item("移除设备…", Command::RemoveDevice, true))
    }

    pub(crate) fn tag_menu(&self, menu: PopupMenu, cx: &App) -> PopupMenu {
        let Some(owner) = self.owner.upgrade() else {
            return menu;
        };
        let workspace = owner.read(cx);
        let Some(tag) = self.target.find_tag(&workspace.project) else {
            return menu;
        };
        if workspace.busy || workspace.write_pending {
            return menu;
        }
        let has_value = workspace
            .snapshot
            .samples
            .get(&tag.id)
            .is_some_and(|sample| sample.value.is_some());
        menu.item(self.command_item("编辑 Tag…", Command::EditTag, true))
            .item(self.command_item("写入值…", Command::EditWrite, workspace.can_write_tag(tag)))
            .separator()
            .item(self.item("复制地址", ContextAction::CopyAddress, true))
            .item(self.item("复制当前值", ContextAction::CopyValue, has_value))
            .separator()
            .item(self.command_item("移除 Tag…", Command::RemoveTag, true))
    }

    pub(crate) fn tag_section_menu(&self, menu: PopupMenu, cx: &App) -> PopupMenu {
        if !self.available(cx) {
            return menu;
        }
        menu.item(self.command_item("添加 Tag…", Command::AddTag, true))
            .item(self.command_item("浏览设备地址…", Command::BrowseTags, true))
            .item(self.command_item("从点表文件导入…", Command::ImportTags, true))
    }

    fn available(&self, cx: &App) -> bool {
        self.owner.upgrade().is_some_and(|owner| {
            let workspace = owner.read(cx);
            !workspace.busy && !workspace.write_pending
        })
    }

    fn command_item(&self, label: &'static str, command: Command, enabled: bool) -> PopupMenuItem {
        self.item(label, ContextAction::Run(command), enabled)
    }

    fn item(&self, label: &'static str, action: ContextAction, enabled: bool) -> PopupMenuItem {
        let actions = self.clone();
        PopupMenuItem::new(label)
            .disabled(!enabled)
            .on_click(move |_, window, cx| {
                let actions = actions.clone();
                // Let the popup restore focus before opening an editor or focusing the write input.
                window.defer(cx, move |window, cx| {
                    if !window.has_active_dialog(cx) {
                        let _ = actions.owner.update(cx, |workspace, cx| {
                            actions.run(action, workspace, window, cx)
                        });
                    }
                });
            })
    }

    fn run(
        &self,
        action: ContextAction,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if workspace.busy || workspace.write_pending {
            return;
        }
        match &self.target {
            ContextTarget::Workspace => {}
            ContextTarget::Device { id, tree_row } => {
                if self.target.find_device(&workspace.project).is_none()
                    || !workspace.select_context_device(id, *tree_row, cx)
                {
                    return;
                }
            }
            ContextTarget::Tag { device_id, id } => {
                // The popup may outlive the visible row. Never fall back to the current selection.
                if workspace.selected_device != *device_id
                    || self.target.find_tag(&workspace.project).is_none()
                    || !workspace.select_visible_tag(id.clone(), cx)
                {
                    return;
                }
            }
        }
        let text = match action {
            ContextAction::Run(command) => {
                workspace.command(command, window, cx);
                return;
            }
            ContextAction::CopyAddress => match &self.target {
                ContextTarget::Tag { .. } => workspace.tag().map(|tag| tag.address.clone()),
                ContextTarget::Device { .. } => {
                    workspace.device().map(|device| device.address.clone())
                }
                ContextTarget::Workspace => None,
            },
            ContextAction::CopyValue => workspace
                .snapshot
                .samples
                .get(&workspace.selected_tag)
                .and_then(|sample| sample.value.as_ref())
                .map(ToString::to_string),
        };
        if let Some(text) = text {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::ContextTarget;
    use wirehub_core::{Access, DataType, Project, Tag};

    #[test]
    fn resolves_tags_by_device_and_id_even_when_names_match() {
        let mut project = Project::empty("右键目标");
        let first = wirehub_simulator::add_device(&mut project);
        let second = wirehub_simulator::add_device(&mut project);
        let devices = &mut project.channels[0].devices;
        let first_tag = Tag::new(
            "同名点".into(),
            "temperature".into(),
            DataType::Double,
            Access::ReadOnly,
        );
        let second_tag = Tag::new(
            "同名点".into(),
            "pressure".into(),
            DataType::Double,
            Access::ReadOnly,
        );
        let first_tag_id = first_tag.id.clone();
        let second_tag_id = second_tag.id.clone();
        devices
            .iter_mut()
            .find(|device| device.id == first)
            .unwrap()
            .put_tag("验收", first_tag);
        devices
            .iter_mut()
            .find(|device| device.id == second)
            .unwrap()
            .put_tag("验收", second_tag);

        let target = ContextTarget::tag(&second, &second_tag_id);
        assert_eq!(target.find_tag(&project).unwrap().address, "pressure");
        assert!(
            ContextTarget::tag(&first, &second_tag_id)
                .find_tag(&project)
                .is_none()
        );

        let devices = &mut project.channels[0].devices;
        devices.retain(|device| device.id != second);
        assert!(target.find_tag(&project).is_none());
        assert_eq!(
            ContextTarget::tag(&first, &first_tag_id)
                .find_tag(&project)
                .unwrap()
                .address,
            "temperature"
        );
    }
}
