use crate::workspace::Workspace;
use anyhow::{Context as _, Result, ensure};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Disableable, IndexPath, WindowExt,
    button::Button,
    checkbox::Checkbox,
    input::{Input, InputState},
    radio::RadioGroup,
    select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState},
    tab::TabBar,
};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    time::Duration,
};
use wirehub_core::{
    Access, BrowseEntry, Channel, DataType, Device, DriverRegistry, LinearScaling, OfflineBackoff,
    Parameters, ScalingMethod, Tag,
};
use wirehub_simulator::POINTS as SIMULATOR_POINTS;

#[derive(Clone, Copy)]
pub enum FieldProtocol {
    Modbus,
    ModbusRtu,
    SiemensS7,
    MitsubishiMc,
    CustomTcp,
    CustomSerial,
    Ads,
    OpcUa,
}

impl FieldProtocol {
    pub(crate) fn from_driver(driver: &str) -> Option<Self> {
        match driver {
            "modbus-tcp" => Some(Self::Modbus),
            "modbus-rtu" => Some(Self::ModbusRtu),
            "siemens-s7" => Some(Self::SiemensS7),
            "mitsubishi-mc" => Some(Self::MitsubishiMc),
            "custom-tcp" => Some(Self::CustomTcp),
            "custom-serial" => Some(Self::CustomSerial),
            "beckhoff-ads" => Some(Self::Ads),
            "opc-ua-client" => Some(Self::OpcUa),
            _ => None,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Modbus => "modbus-tcp",
            Self::ModbusRtu => "modbus-rtu",
            Self::SiemensS7 => "siemens-s7",
            Self::MitsubishiMc => "mitsubishi-mc",
            Self::CustomTcp => "custom-tcp",
            Self::CustomSerial => "custom-serial",
            Self::Ads => "beckhoff-ads",
            Self::OpcUa => "opc-ua-client",
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Modbus => "Modbus TCP",
            Self::ModbusRtu => "Modbus RTU",
            Self::SiemensS7 => "Siemens S7",
            Self::MitsubishiMc => "Mitsubishi MC",
            Self::CustomTcp => "自定义 TCP/IP",
            Self::CustomSerial => "自定义串口",
            Self::Ads => "Beckhoff ADS",
            Self::OpcUa => "OPC UA Client",
        }
    }
}

fn input(value: impl Into<SharedString>, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    let value = value.into();
    cx.new(|cx| InputState::new(window, cx).default_value(value))
}

fn field(label: &'static str, input: &Entity<InputState>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(label)
        .child(Input::new(input))
}

fn parameter(device: &Device, key: &str, default: &str) -> String {
    device
        .parameters
        .get(key)
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string())
        })
        .unwrap_or_else(|| default.to_owned())
}

fn get(input: &Entity<InputState>, cx: &App) -> String {
    input.read(cx).value().trim().to_owned()
}

type FormResult = Option<String>;

#[derive(Clone, Copy)]
enum DeviceEditorMode {
    Add,
    Edit,
    Copy,
}

impl DeviceEditorMode {
    fn label(self) -> &'static str {
        match self {
            Self::Add => "添加",
            Self::Edit => "编辑",
            Self::Copy => "复制",
        }
    }
}

struct DeviceDraft {
    protocol: FieldProtocol,
    existing: Option<(Channel, Device)>,
    name: Entity<InputState>,
    address: Entity<InputState>,
    unit_or_net_id: Entity<InputState>,
    order_or_port: Entity<InputState>,
    scan: Entity<InputState>,
    channel_name: Entity<InputState>,
    timeout: Entity<InputState>,
    reconnect: Entity<InputState>,
    backoff_after_failures: Entity<InputState>,
    backoff_max_delay: Entity<InputState>,
    show_advanced: bool,
    ads_notifications: bool,
    serial: Option<SerialDeviceDraft>,
    custom_query: Option<CustomQueryDraft>,
    ua: Option<UaDeviceDraft>,
    registry: DriverRegistry,
    runtime: tokio::runtime::Handle,
    result: FormResult,
}

struct SerialDeviceDraft {
    baud_rate: Entity<InputState>,
    parity: Entity<InputState>,
    stop_bits: Entity<InputState>,
    rtu_response_timeout: Option<Entity<InputState>>,
}

impl SerialDeviceDraft {
    fn configure(&self, parameters: &mut Parameters, cx: &App) -> Result<()> {
        let baud_rate: u32 = get(&self.baud_rate, cx)
            .parse()
            .context("波特率必须为整数")?;
        let stop_bits: u8 = get(&self.stop_bits, cx)
            .parse()
            .context("停止位必须为整数")?;
        parameters.insert("baud_rate".into(), baud_rate.into());
        parameters.insert(
            "parity".into(),
            get(&self.parity, cx).to_ascii_lowercase().into(),
        );
        parameters.insert("stop_bits".into(), stop_bits.into());
        if let Some(response_timeout) = &self.rtu_response_timeout {
            let response_timeout = get(response_timeout, cx);
            if response_timeout.is_empty() {
                parameters.remove("response_timeout_ms");
            } else {
                let milliseconds: u64 = response_timeout
                    .parse()
                    .context("串口应答超时必须为毫秒整数")?;
                parameters.insert("response_timeout_ms".into(), milliseconds.into());
            }
        }
        Ok(())
    }

    fn fields(&self) -> Div {
        div()
            .flex()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(field("波特率", &self.baud_rate)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(field("校验位", &self.parity)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(field("停止位", &self.stop_bits)),
            )
    }
}

struct CustomQueryDraft {
    request_hex: Entity<InputState>,
    response_bytes: Entity<InputState>,
    byte_order: Entity<InputState>,
}

impl CustomQueryDraft {
    fn configure(&self, parameters: &mut Parameters, cx: &App) -> Result<()> {
        let response_bytes: u32 = get(&self.response_bytes, cx)
            .parse()
            .context("响应长度必须为整数")?;
        parameters.insert("request_hex".into(), get(&self.request_hex, cx).into());
        parameters.insert("response_bytes".into(), response_bytes.into());
        parameters.insert(
            "byte_order".into(),
            get(&self.byte_order, cx).to_ascii_lowercase().into(),
        );
        Ok(())
    }
}

struct UaDeviceDraft {
    secure: bool,
    subscribe: bool,
    security_policy: Entity<SelectState<Vec<&'static str>>>,
    deadband: Entity<InputState>,
    username: Entity<InputState>,
    password_env: Entity<InputState>,
    pki_dir: Entity<InputState>,
}

impl UaDeviceDraft {
    fn configure(&self, parameters: &mut Parameters, cx: &App) -> Result<()> {
        let security = if self.secure {
            "secure"
        } else {
            "local-read-only"
        };
        parameters.insert("security".into(), security.into());
        parameters.insert("subscribe".into(), self.subscribe.into());
        parameters.insert("pki_dir".into(), get(&self.pki_dir, cx).into());
        if self.secure {
            let policy = self
                .security_policy
                .read(cx)
                .selected_value()
                .copied()
                .unwrap_or("Basic256Sha256");
            parameters.insert("security_policy".into(), policy.into());
            parameters.insert("username".into(), get(&self.username, cx).into());
            parameters.insert("password_env".into(), get(&self.password_env, cx).into());
        } else {
            parameters.remove("security_policy");
            parameters.remove("username");
            parameters.remove("password_env");
        }
        let deadband = get(&self.deadband, cx);
        if !self.subscribe || deadband.is_empty() {
            parameters.remove("deadband");
        } else {
            let deadband: f64 = deadband.parse().context("绝对死区须为有限且非负的数值")?;
            ensure!(
                deadband.is_finite() && deadband >= 0.,
                "绝对死区须为有限且非负的数值"
            );
            parameters.insert("deadband".into(), deadband.into());
        }
        Ok(())
    }
}

impl DeviceDraft {
    fn channel(&self, cx: &App) -> Result<Channel> {
        let name = get(&self.name, cx);
        ensure!(!name.is_empty(), "设备名称不能为空");
        let scan_ms = get(&self.scan, cx)
            .parse()
            .context("扫描周期必须为毫秒整数")?;
        ensure!(
            (10..=86_400_000).contains(&scan_ms),
            "扫描周期需要 10 到 86400000 ms"
        );
        let mut parameters = self
            .existing
            .as_ref()
            .map(|(_, device)| device.parameters.clone())
            .unwrap_or_default();
        match self.protocol {
            FieldProtocol::Modbus | FieldProtocol::ModbusRtu => {
                parameters.insert(
                    "unit_id".into(),
                    get(&self.unit_or_net_id, cx)
                        .parse::<u8>()
                        .context("Unit ID 必须为整数")?
                        .into(),
                );
                parameters.insert("word_order".into(), get(&self.order_or_port, cx).into());
            }
            FieldProtocol::Ads => {
                parameters.insert("ams_net_id".into(), get(&self.unit_or_net_id, cx).into());
                parameters.insert("notifications".into(), self.ads_notifications.into());
                parameters.insert(
                    "ads_port".into(),
                    get(&self.order_or_port, cx)
                        .parse::<u16>()
                        .context("ADS 端口必须为整数")?
                        .into(),
                );
            }
            FieldProtocol::SiemensS7 => {
                let rack: u8 = get(&self.unit_or_net_id, cx)
                    .parse()
                    .context("机架号必须为整数")?;
                let slot: u8 = get(&self.order_or_port, cx)
                    .parse()
                    .context("槽位号必须为整数")?;
                parameters.insert("rack".into(), rack.into());
                parameters.insert("slot".into(), slot.into());
            }
            FieldProtocol::MitsubishiMc
            | FieldProtocol::CustomTcp
            | FieldProtocol::CustomSerial => {}
            FieldProtocol::OpcUa => self
                .ua
                .as_ref()
                .context("缺少 OPC UA Client 表单")?
                .configure(&mut parameters, cx)?,
        }
        if let Some(serial) = &self.serial {
            serial.configure(&mut parameters, cx)?;
        }
        if let Some(custom_query) = &self.custom_query {
            custom_query.configure(&mut parameters, cx)?;
        }
        let (mut channel, mut device) = self.existing.clone().unwrap_or_else(|| {
            (
                Channel {
                    name: self.protocol.name().into(),
                    driver: self.protocol.key().into(),
                    parameters: Parameters::new(),
                    timeout_ms: 1500,
                    reconnect_ms: 1000,
                    offline_backoff: None,
                    devices: Vec::new(),
                },
                Device {
                    id: format!("{}-{}", self.protocol.key(), uuid::Uuid::new_v4()),
                    name: String::new(),
                    address: String::new(),
                    parameters: Parameters::new(),
                    scan_ms,
                    scan_mode: Default::default(),
                    groups: Vec::new(),
                },
            )
        });
        device.name = name;
        device.address = get(&self.address, cx);
        device.parameters = parameters;
        device.scan_ms = scan_ms;
        channel.name = get(&self.channel_name, cx);
        ensure!(!channel.name.is_empty(), "通道名称不能为空");
        channel.timeout_ms = get(&self.timeout, cx)
            .parse()
            .context("超时必须为毫秒整数")?;
        channel.reconnect_ms = get(&self.reconnect, cx)
            .parse()
            .context("重连间隔必须为毫秒整数")?;
        ensure!(
            (10..=86_400_000).contains(&channel.timeout_ms)
                && (10..=86_400_000).contains(&channel.reconnect_ms),
            "超时和重连间隔需要 10 到 86400000 ms"
        );
        let failure_threshold = get(&self.backoff_after_failures, cx);
        let maximum_delay = get(&self.backoff_max_delay, cx);
        channel.offline_backoff = if failure_threshold.is_empty() && maximum_delay.is_empty() {
            None
        } else {
            let policy = OfflineBackoff {
                after_failures: failure_threshold
                    .parse()
                    .context("请填写整数退避起始次数")?,
                max_delay_ms: maximum_delay
                    .parse()
                    .context("请填写最长重连间隔（毫秒整数）")?,
            };
            policy.validate(channel.reconnect_ms)?;
            Some(policy)
        };
        channel.devices = vec![device];
        self.registry
            .get(&channel.driver)?
            .validate(&channel, &channel.devices[0])?;
        Ok(channel)
    }

    fn test(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let built = self
            .channel(cx)
            .and_then(|channel| Ok((self.registry.get(&channel.driver)?.clone(), channel)));
        let (driver, channel) = match built {
            Ok(entry) => entry,
            Err(error) => {
                self.result = Some(format!("配置有误 · {error:#}"));
                cx.notify();
                return;
            }
        };
        self.result = Some("正在测试连接…".into());
        let task = self.runtime.spawn(async move {
            let limit = Duration::from_millis(channel.timeout_ms);
            let mut session = driver.session(&channel, &channel.devices[0]);
            let outcome = tokio::time::timeout(limit, session.connect())
                .await
                .context("连接超时")
                .and_then(|result| result);
            let _ = tokio::time::timeout(limit, session.disconnect()).await;
            outcome
        });
        cx.spawn(async move |form, cx| {
            let result = task.await.context("测试任务异常").and_then(|result| result);
            let _ = form.update(cx, |form, cx| {
                form.result = Some(match result {
                    Ok(()) if form.serial.is_some() => {
                        "串口已打开。添加 Tag 后可验证设备应答。".into()
                    }
                    Ok(()) => "连接成功。添加 Tag 后可验证读数。".into(),
                    Err(error) => format!("连接失败 · {error:#}"),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for DeviceDraft {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let labels = match self.protocol {
            FieldProtocol::Modbus => Some(("Unit ID", "寄存器字序 high_first / low_first")),
            FieldProtocol::ModbusRtu => {
                Some(("从站地址（1–247）", "寄存器字序 high_first / low_first"))
            }
            FieldProtocol::Ads => Some(("目标 AMS Net ID", "ADS 端口")),
            FieldProtocol::SiemensS7 => Some(("机架号（Rack）", "槽位号（Slot）")),
            FieldProtocol::MitsubishiMc
            | FieldProtocol::CustomTcp
            | FieldProtocol::CustomSerial
            | FieldProtocol::OpcUa => None,
        };
        let testing = self.result.as_deref() == Some("正在测试连接…");
        let max_height = (window.viewport_size().height - px(165.)).max(px(180.));
        div()
            .id("field-device-settings")
            .flex()
            .flex_col()
            .max_h(max_height)
            .overflow_y_scroll()
            .gap(px(8.))
            .child(field("设备名称", &self.name))
            .child(field(
                match self.protocol {
                    FieldProtocol::OpcUa => "OPC UA 端点 URL",
                    FieldProtocol::ModbusRtu | FieldProtocol::CustomSerial => "串口（例如 COM3）",
                    _ => "设备 IP:端口",
                },
                &self.address,
            ))
            .when_some(labels, |form, (middle, last)| {
                form.child(field(middle, &self.unit_or_net_id))
                    .child(field(last, &self.order_or_port))
            })
            .when_some(self.serial.as_ref(), |form, serial| {
                form.child(serial.fields())
                    .child("8 位数据位。校验位填写 even、odd 或 none。")
            })
            .when_some(self.custom_query.as_ref(), |form, query| {
                form.child(field("请求报文（十六进制）", &query.request_hex))
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(
                                field("固定响应长度（字节）", &query.response_bytes)
                                    .flex_1()
                                    .min_w_0(),
                            )
                            .child(
                                field("字节序 little / big", &query.byte_order)
                                    .flex_1()
                                    .min_w_0(),
                            ),
                    )
            })
            .child(field("扫描周期（ms）", &self.scan))
            .when_some(self.ua.as_ref(), |form, ua| {
                form.child(
                    Checkbox::new("ua-client-secure")
                        .label("签名并加密")
                        .checked(ua.secure)
                        .on_click(cx.listener(|draft, checked, _, cx| {
                            if let Some(ua) = &mut draft.ua {
                                ua.secure = *checked;
                                cx.notify();
                            }
                        })),
                )
                .when(ua.secure, |form| {
                    form.child(
                        div()
                            .child("安全策略")
                            .child(Select::new(&ua.security_policy)),
                    )
                    .child(field("用户名（可选）", &ua.username))
                    .child(field(
                        "口令环境变量名（使用用户名时必填）",
                        &ua.password_env,
                    ))
                })
                .when(!ua.secure, |form| {
                    form.child("本机只读模式仅接受回环地址。")
                })
                .child(
                    Checkbox::new("ua-client-subscribe")
                        .label("使用 OPC UA 原生订阅")
                        .checked(ua.subscribe)
                        .on_click(cx.listener(|draft, checked, _, cx| {
                            if let Some(ua) = &mut draft.ua {
                                ua.subscribe = *checked;
                                cx.notify();
                            }
                        })),
                )
                .when(ua.subscribe, |form| {
                    form.child(field(
                        "数值订阅绝对死区（设备单位，留空关闭）",
                        &ua.deadband,
                    ))
                })
            })
            .when(matches!(self.protocol, FieldProtocol::Ads), |form| {
                form.child(
                    Checkbox::new("ads-notifications")
                        .label("启用 ADS 原生变化通知")
                        .checked(self.ads_notifications)
                        .on_click(cx.listener(|draft, checked, _, cx| {
                            draft.ads_notifications = *checked;
                            cx.notify();
                        })),
                )
            })
            .child(
                Checkbox::new("channel-settings")
                    .label("显示通道设置")
                    .checked(self.show_advanced)
                    .on_click(cx.listener(|draft, checked, _, cx| {
                        draft.show_advanced = *checked;
                        cx.notify();
                    })),
            )
            .when(self.show_advanced, |form| {
                form.child(field("通道名称", &self.channel_name))
                    .child(field("请求超时（ms）", &self.timeout))
                    .child(field("重连间隔（ms）", &self.reconnect))
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(field("退避起始次数", &self.backoff_after_failures)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(field("最长重连间隔（ms）", &self.backoff_max_delay)),
                            ),
                    )
                    .child("退避两项留空时使用固定重连间隔。")
                    .when_some(
                        self.serial
                            .as_ref()
                            .and_then(|serial| serial.rtu_response_timeout.as_ref()),
                        |form, response_timeout| {
                            form.child(field("串口应答超时（ms，留空自动）", response_timeout))
                        },
                    )
                    .when_some(self.ua.as_ref(), |form, ua| {
                        form.child(field("客户端 PKI 目录（留空使用默认位置）", &ua.pki_dir))
                    })
            })
            .child(
                Button::new("test-device")
                    .label("测试连接")
                    .on_click(cx.listener(move |form, event, window, cx| {
                        if !testing {
                            form.test(event, window, cx);
                        }
                    })),
            )
            .children(self.result.as_ref().map(|message| {
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(message.clone())
            }))
    }
}

struct TagDraft {
    name: Entity<InputState>,
    source: TagSource,
    group: Entity<InputState>,
    scan: Entity<InputState>,
    unit: Entity<InputState>,
    description: Entity<InputState>,
    scaling: ScalingDraft,
    active_tab: usize,
    error: FormResult,
}

struct ScalingDraft {
    enabled: bool,
    method: ScalingMethod,
    output_type: Entity<SelectState<Vec<&'static str>>>,
    raw_low: Entity<InputState>,
    raw_high: Entity<InputState>,
    engineering_low: Entity<InputState>,
    engineering_high: Entity<InputState>,
    clamp_low: bool,
    clamp_high: bool,
}

impl ScalingDraft {
    fn new(existing: Option<LinearScaling>, window: &mut Window, cx: &mut App) -> Self {
        let values = existing.unwrap_or(LinearScaling {
            method: ScalingMethod::Linear,
            output_type: DataType::Double,
            raw_low: 0.,
            raw_high: 100.,
            engineering_low: 0.,
            engineering_high: 100.,
            clamp_low: false,
            clamp_high: false,
        });
        let output_types = vec![
            "Double", "Float", "Int16", "UInt16", "Int32", "UInt32", "Int64", "UInt64",
        ];
        let output_label = format!("{:?}", values.output_type);
        let selected_index = output_types.iter().position(|label| *label == output_label);
        let output_type = cx.new(|cx| {
            SelectState::new(
                output_types,
                selected_index.map(|row| IndexPath::default().row(row)),
                window,
                cx,
            )
        });
        Self {
            enabled: existing.is_some(),
            method: values.method,
            output_type,
            raw_low: input(values.raw_low.to_string(), window, cx),
            raw_high: input(values.raw_high.to_string(), window, cx),
            engineering_low: input(values.engineering_low.to_string(), window, cx),
            engineering_high: input(values.engineering_high.to_string(), window, cx),
            clamp_low: values.clamp_low,
            clamp_high: values.clamp_high,
        }
    }

    fn configured(&self, kind: DataType, cx: &App) -> Result<Option<LinearScaling>> {
        if !self.enabled {
            return Ok(None);
        }
        let scaling = LinearScaling {
            method: self.method,
            output_type: parse_type(
                self.output_type
                    .read(cx)
                    .selected_value()
                    .copied()
                    .unwrap_or("Double"),
            )?,
            raw_low: get(&self.raw_low, cx)
                .parse()
                .context("原始量程下限应为数字")?,
            raw_high: get(&self.raw_high, cx)
                .parse()
                .context("原始量程上限应为数字")?,
            engineering_low: get(&self.engineering_low, cx)
                .parse()
                .context("工程量程下限应为数字")?,
            engineering_high: get(&self.engineering_high, cx)
                .parse()
                .context("工程量程上限应为数字")?,
            clamp_low: self.clamp_low,
            clamp_high: self.clamp_high,
        };
        scaling.validate(kind)?;
        Ok(Some(scaling))
    }

    fn fields(&self, cx: &Context<TagDraft>) -> Div {
        let pair = |left, left_input, right, right_input| {
            div()
                .flex()
                .gap(px(8.))
                .child(field(left, left_input).min_w_0().flex_1())
                .child(field(right, right_input).min_w_0().flex_1())
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                Checkbox::new("tag-scaling")
                    .label("启用工程量换算")
                    .checked(self.enabled)
                    .on_click(cx.listener(|draft, checked, _, cx| {
                        draft.scaling.enabled = *checked;
                        draft.error = None;
                        cx.notify();
                    })),
            )
            .when(self.enabled, |element| {
                element
                    .child(
                        RadioGroup::horizontal("tag-scaling-method")
                            .children(["线性", "平方根"])
                            .selected_index(Some(usize::from(
                                self.method == ScalingMethod::SquareRoot,
                            )))
                            .on_click(cx.listener(|draft, index, _, cx| {
                                draft.scaling.method = if *index == 0 {
                                    ScalingMethod::Linear
                                } else {
                                    ScalingMethod::SquareRoot
                                };
                                draft.error = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .child("发布类型")
                            .child(Select::new(&self.output_type)),
                    )
                    .child(pair(
                        "原始量程下限",
                        &self.raw_low,
                        "原始量程上限",
                        &self.raw_high,
                    ))
                    .child(pair(
                        "工程量程下限",
                        &self.engineering_low,
                        "工程量程上限",
                        &self.engineering_high,
                    ))
                    .child(
                        div()
                            .flex()
                            .gap(px(12.))
                            .child(
                                Checkbox::new("scale-clamp-low")
                                    .label("读数钳位下限")
                                    .checked(self.clamp_low)
                                    .on_click(cx.listener(|draft, checked, _, cx| {
                                        draft.scaling.clamp_low = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Checkbox::new("scale-clamp-high")
                                    .label("读数钳位上限")
                                    .checked(self.clamp_high)
                                    .on_click(cx.listener(|draft, checked, _, cx| {
                                        draft.scaling.clamp_high = *checked;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child("可写点使用工程量输入，并在写入前检查量程。"),
                    )
            })
    }
}

enum TagSource {
    Simulator {
        selected: usize,
        suggested_names: [String; SIMULATOR_POINTS.len()],
    },
    Manual {
        driver: String,
        address: Entity<InputState>,
        kind: Entity<InputState>,
        allow_write: bool,
        writable: bool,
    },
}

fn simulator_tag_names(device: &Device) -> [String; SIMULATOR_POINTS.len()] {
    let used: HashSet<_> = device.tags().map(|tag| tag.name.as_str()).collect();
    std::array::from_fn(|index| {
        let base = SIMULATOR_POINTS[index].name;
        let mut name = base.to_owned();
        let mut suffix = 2;
        while used.contains(name.as_str()) {
            name = format!("{base} {suffix}");
            suffix += 1;
        }
        name
    })
}

impl TagDraft {
    fn configured_tag(&self, existing_id: Option<&str>, cx: &App) -> Result<(String, Tag)> {
        let group = get(&self.group, cx);
        let name = get(&self.name, cx);
        ensure!(!name.is_empty(), "Tag 名称不能为空");
        ensure!(!group.is_empty(), "点组名称不能为空");
        let (address, kind, access) = match &self.source {
            TagSource::Simulator { selected, .. } => {
                let point = &SIMULATOR_POINTS[*selected];
                (point.address.to_owned(), point.data_type, Access::ReadOnly)
            }
            TagSource::Manual {
                address,
                kind,
                writable,
                ..
            } => {
                let address = get(address, cx);
                ensure!(!address.is_empty(), "Tag 地址不能为空");
                let access = if *writable {
                    Access::ReadWrite
                } else {
                    Access::ReadOnly
                };
                (address, parse_type(&get(kind, cx))?, access)
            }
        };
        let mut tag = Tag::new(name, address, kind, access);
        if let Some(id) = existing_id {
            tag.id = id.to_owned();
        }
        let period = get(&self.scan, cx);
        if !period.is_empty() {
            tag.scan_ms = Some(period.parse().context("Tag 扫描周期必须为毫秒整数")?);
        }
        tag.unit = get(&self.unit, cx);
        tag.description = get(&self.description, cx);
        tag.scaling = self.scaling.configured(kind, cx)?;
        Ok((group, tag))
    }

    fn select_simulator_point(
        &mut self,
        index: &usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let TagSource::Simulator {
            selected,
            suggested_names,
        } = &mut self.source
        else {
            return;
        };
        if selected == index {
            return;
        }
        let old = &SIMULATOR_POINTS[*selected];
        let new = &SIMULATOR_POINTS[*index];
        let current_name = get(&self.name, cx);
        if current_name == old.name || current_name == suggested_names[*selected] {
            self.name.update(cx, |state, cx| {
                state.set_value(suggested_names[*index].clone(), window, cx)
            });
        }
        for (input, old_value, new_value) in [
            (&self.unit, old.unit, new.unit),
            (&self.description, old.description, new.description),
        ] {
            // Keep operator-entered metadata when the data source changes.
            if get(input, cx) == old_value {
                input.update(cx, |state, cx| state.set_value(new_value, window, cx));
            }
        }
        *selected = *index;
        self.error = None;
        cx.notify();
    }

    fn source_fields(&self, cx: &Context<Self>) -> Div {
        let form = div().flex().flex_col().gap(px(8.));
        match &self.source {
            TagSource::Simulator { selected, .. } => form
                .child("模拟数据源")
                .child(
                    RadioGroup::vertical("simulator-points")
                        .selected_index(Some(*selected))
                        .children(SIMULATOR_POINTS.iter().map(|point| {
                            format!("{} · {} · {:?}", point.name, point.address, point.data_type)
                        }))
                        .on_click(cx.listener(Self::select_simulator_point)),
                )
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child("模拟点为只读。同一数据源可用不同名称添加多个 Tag。"),
                ),
            TagSource::Manual {
                driver,
                address,
                kind,
                allow_write,
                writable,
            } => {
                let (label, hint) = match driver.as_str() {
                    "modbus-tcp" | "modbus-rtu" => (
                        "Modbus 地址",
                        "使用零基偏移，例如 holding:0。coil 和 discrete 使用 Bool。",
                    ),
                    "siemens-s7" => (
                        "Siemens S7 绝对地址",
                        "例如 DB1.DBX0.0（Bool）、DB1.DBW2（16 位）、DB1.DBD4（32 位）。",
                    ),
                    "mitsubishi-mc" => (
                        "MELSEC 设备地址",
                        "例如 D100（字）、M0（Bool）、X1A（十六进制只读输入）。",
                    ),
                    "custom-tcp" | "custom-serial" => (
                        "响应偏移",
                        "例如 byte:0（从第 0 字节解码）或 bit:3.1（Bool，第 3 字节的第 1 位）。",
                    ),
                    "beckhoff-ads" => ("PLC 符号", "输入完整的 PLC 符号，例如 MAIN.Counter。"),
                    "opc-ua-client" => (
                        "OPC UA 节点地址",
                        "可从设备浏览选择，手填示例 nsu=urn:example:plc;s=Counter。",
                    ),
                    _ => ("协议地址", "按当前驱动的地址格式填写。"),
                };
                form.child(field(label, address))
                    .child(div().text_color(cx.theme().muted_foreground).child(hint))
                    .child(field(
                        "设备数据类型（如 Bool、Int32、UInt16、Float、Double）",
                        kind,
                    ))
                    .when(*allow_write, |form| {
                        form.child(
                            Checkbox::new("tag-writable")
                                .label("允许写入")
                                .checked(*writable)
                                .on_click(cx.listener(|form, checked, _, cx| {
                                    if let TagSource::Manual { writable, .. } = &mut form.source {
                                        *writable = *checked;
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .when(!*allow_write, |form| {
                        form.child("此端点以本机只读模式连接。")
                    })
            }
        }
    }
}

impl Render for TagDraft {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fields = if self.active_tab == 1 {
            self.scaling.fields(cx)
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(self.source_fields(cx))
                .child(field("Tag 名称", &self.name))
                .child(field("组名", &self.group))
                .child(field("扫描周期（ms，留空使用设备周期）", &self.scan))
                .child(field("工程单位", &self.unit))
                .child(field("描述", &self.description))
        };
        // Keep the dialog actions visible even at the workbench's minimum window height.
        let fields_height = (window.viewport_size().height * 0.85 - px(155.)).max(px(180.));
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                TabBar::new("tag-editor-tabs")
                    .children(["基本信息", "工程量换算"])
                    .selected_index(self.active_tab)
                    .on_click(cx.listener(|draft, index, _, cx| {
                        draft.active_tab = *index;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id(("tag-editor-fields", self.active_tab))
                    .max_h(fields_height)
                    .overflow_y_scroll()
                    .child(fields),
            )
            .children(
                self.error
                    .as_ref()
                    .map(|error| div().text_color(cx.theme().danger).child(error.clone())),
            )
    }
}

fn parse_type(value: &str) -> Result<DataType> {
    match value.to_ascii_lowercase().as_str() {
        "bool" => Ok(DataType::Bool),
        "int16" => Ok(DataType::Int16),
        "uint16" => Ok(DataType::UInt16),
        "int32" => Ok(DataType::Int32),
        "uint32" => Ok(DataType::UInt32),
        "int64" => Ok(DataType::Int64),
        "uint64" => Ok(DataType::UInt64),
        "float" => Ok(DataType::Float),
        "double" => Ok(DataType::Double),
        "string" => Ok(DataType::String),
        "bytearray" => Ok(DataType::ByteArray),
        _ => anyhow::bail!("未知的数据类型：{value}"),
    }
}

impl Workspace {
    pub(crate) fn remove_device(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(device) = self.device() else {
            self.log("请先选择设备");
            return;
        };
        let id = device.id.clone();
        let message = format!(
            "将从项目配置移除 {} 及其 {} 个 Tag。保存项目后生效于工程文件。",
            device.name,
            device.tags().count()
        );
        let owner = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let owner = owner.clone();
            let id = id.clone();
            dialog
                .title("移除设备")
                .confirm()
                .child(message.clone())
                .on_ok(move |_, _, cx| {
                    owner
                        .update(cx, |workspace, cx| {
                            let mut project = workspace.project.clone();
                            for channel in &mut project.channels {
                                channel.devices.retain(|device| device.id != id);
                            }
                            let next = project
                                .channels
                                .iter()
                                .flat_map(|channel| &channel.devices)
                                .next()
                                .map(|device| device.id.clone())
                                .unwrap_or_default();
                            match workspace.apply_project_edit(
                                project,
                                std::slice::from_ref(&id),
                                Some(next),
                                "已移除设备",
                                cx,
                            ) {
                                Ok(()) => true,
                                Err(error) => {
                                    workspace.log(format!("无法移除设备 · {error:#}"));
                                    false
                                }
                            }
                        })
                        .unwrap_or(false)
                })
        });
    }

    pub(crate) fn remove_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tag) = self.tag() else {
            self.log("请先选择 Tag");
            return;
        };
        let id = tag.id.clone();
        let device_id = self.selected_device.clone();
        let message = format!(
            "将从项目配置移除 {}，地址为 {}。保存项目后生效于工程文件。",
            tag.name, tag.address
        );
        let owner = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let owner = owner.clone();
            let id = id.clone();
            let device_id = device_id.clone();
            dialog
                .title("移除 Tag")
                .confirm()
                .child(message.clone())
                .on_ok(move |_, _, cx| {
                    owner
                        .update(cx, |workspace, cx| {
                            let mut project = workspace.project.clone();
                            if let Some(device) = project
                                .channels
                                .iter_mut()
                                .flat_map(|channel| &mut channel.devices)
                                .find(|device| device.id == device_id)
                            {
                                for group in &mut device.groups {
                                    group.tags.retain(|tag| tag.id != id);
                                }
                            }
                            match workspace.apply_project_edit(
                                project,
                                std::slice::from_ref(&device_id),
                                None,
                                "已移除 Tag",
                                cx,
                            ) {
                                Ok(()) => true,
                                Err(error) => {
                                    workspace.log(format!("无法移除 Tag · {error:#}"));
                                    false
                                }
                            }
                        })
                        .unwrap_or(false)
                })
        });
    }

    pub(crate) fn add_field_device(
        &mut self,
        protocol: FieldProtocol,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_device_editor(protocol, None, DeviceEditorMode::Add, window, cx);
    }

    pub(crate) fn edit_field_device(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_selected_device_editor(DeviceEditorMode::Edit, window, cx);
    }

    pub(crate) fn copy_field_device(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_selected_device_editor(DeviceEditorMode::Copy, window, cx);
    }

    fn open_selected_device_editor(
        &mut self,
        mode: DeviceEditorMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self.project.channels.iter().find_map(|channel| {
            channel
                .devices
                .iter()
                .find(|device| device.id == self.selected_device)
                .map(|device| (channel, device))
        });
        let Some((channel, device)) = selected else {
            self.log("请先选择设备");
            return;
        };
        let Some(protocol) = FieldProtocol::from_driver(&channel.driver) else {
            self.log("该驱动的配置由项目文件提供");
            return;
        };
        let mut channel_parameters = channel.clone();
        channel_parameters.devices.clear();
        let mut device = device.clone();
        if matches!(mode, DeviceEditorMode::Copy) {
            device.id = format!("{}-{}", protocol.key(), uuid::Uuid::new_v4());
            device.name.push_str(" 副本");
            device.address.clear();
            for tag in device.groups.iter_mut().flat_map(|group| &mut group.tags) {
                tag.id = uuid::Uuid::new_v4().to_string();
            }
        }
        self.open_device_editor(
            protocol,
            Some((channel_parameters, device)),
            mode,
            window,
            cx,
        );
    }

    fn open_device_editor(
        &mut self,
        protocol: FieldProtocol,
        existing: Option<(Channel, Device)>,
        mode: DeviceEditorMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (address, unit, order) = match protocol {
            FieldProtocol::Modbus => ("127.0.0.1:502", "1", "high_first"),
            FieldProtocol::ModbusRtu => ("", "1", "high_first"),
            FieldProtocol::SiemensS7 => ("", "0", "1"),
            FieldProtocol::MitsubishiMc
            | FieldProtocol::CustomTcp
            | FieldProtocol::CustomSerial => ("", "", ""),
            FieldProtocol::Ads => ("127.0.0.1:48898", "1.2.3.4.1.1", "851"),
            FieldProtocol::OpcUa => ("opc.tcp://127.0.0.1:4840", "", ""),
        };
        let device = existing.as_ref().map(|(_, device)| device);
        let values = match (protocol, device) {
            (FieldProtocol::Modbus | FieldProtocol::ModbusRtu, Some(device)) => (
                parameter(device, "unit_id", unit),
                parameter(device, "word_order", order),
            ),
            (FieldProtocol::Ads, Some(device)) => (
                parameter(device, "ams_net_id", unit),
                parameter(device, "ads_port", order),
            ),
            (FieldProtocol::SiemensS7, Some(device)) => (
                parameter(device, "rack", unit),
                parameter(device, "slot", order),
            ),
            _ => (unit.to_owned(), order.to_owned()),
        };
        let name = device
            .map_or(protocol.name(), |device| device.name.as_str())
            .to_owned();
        let address = device
            .map_or(address, |device| device.address.as_str())
            .to_owned();
        let scan = device.map_or(500, |device| device.scan_ms).to_string();
        let ads_notifications = device
            .and_then(|device| device.parameters.get("notifications"))
            .and_then(|value| value.as_bool())
            .unwrap_or_default();
        let channel = existing.as_ref().map(|(channel, _)| channel);
        let channel_name = channel
            .map_or(protocol.name(), |channel| channel.name.as_str())
            .to_owned();
        let timeout = channel
            .map_or(1_500, |channel| channel.timeout_ms)
            .to_string();
        let reconnect = channel
            .map_or(1_000, |channel| channel.reconnect_ms)
            .to_string();
        let backoff = channel.and_then(|channel| channel.offline_backoff);
        let backoff_after_failures =
            backoff.map_or_else(String::new, |policy| policy.after_failures.to_string());
        let backoff_max_delay =
            backoff.map_or_else(String::new, |policy| policy.max_delay_ms.to_string());
        let entry = |key: &str, default: &str| {
            device.map_or_else(
                || default.to_owned(),
                |device| parameter(device, key, default),
            )
        };
        let serial = matches!(
            protocol,
            FieldProtocol::ModbusRtu | FieldProtocol::CustomSerial
        )
        .then(|| SerialDeviceDraft {
            baud_rate: input(entry("baud_rate", "19200"), window, cx),
            parity: input(entry("parity", "even"), window, cx),
            stop_bits: input(entry("stop_bits", "1"), window, cx),
            rtu_response_timeout: matches!(protocol, FieldProtocol::ModbusRtu)
                .then(|| input(entry("response_timeout_ms", ""), window, cx)),
        });
        let custom_query = matches!(
            protocol,
            FieldProtocol::CustomTcp | FieldProtocol::CustomSerial
        )
        .then(|| CustomQueryDraft {
            request_hex: input(entry("request_hex", ""), window, cx),
            response_bytes: input(entry("response_bytes", ""), window, cx),
            byte_order: input(entry("byte_order", "little"), window, cx),
        });
        let ua = matches!(protocol, FieldProtocol::OpcUa).then(|| {
            let policies = vec![
                "Basic256Sha256",
                "Aes128Sha256RsaOaep",
                "Aes256Sha256RsaPss",
            ];
            let policy = entry("security_policy", "Basic256Sha256");
            let policy_row = policies
                .iter()
                .position(|item| *item == policy)
                .unwrap_or(0);
            let security_policy = cx.new(|cx| {
                SelectState::new(
                    policies,
                    Some(IndexPath::default().row(policy_row)),
                    window,
                    cx,
                )
            });
            UaDeviceDraft {
                secure: entry("security", "secure") != "local-read-only",
                subscribe: entry("subscribe", "true") == "true",
                security_policy,
                deadband: input(entry("deadband", ""), window, cx),
                username: input(entry("username", ""), window, cx),
                password_env: input(entry("password_env", ""), window, cx),
                pki_dir: input(entry("pki_dir", ""), window, cx),
            }
        });
        let form = cx.new(|cx| DeviceDraft {
            protocol,
            serial,
            custom_query,
            ua,
            existing,
            name: input(name, window, cx),
            address: input(address, window, cx),
            unit_or_net_id: input(values.0, window, cx),
            order_or_port: input(values.1, window, cx),
            scan: input(scan, window, cx),
            channel_name: input(channel_name, window, cx),
            timeout: input(timeout, window, cx),
            reconnect: input(reconnect, window, cx),
            backoff_after_failures: input(backoff_after_failures, window, cx),
            backoff_max_delay: input(backoff_max_delay, window, cx),
            show_advanced: false,
            ads_notifications,
            registry: self.registry.clone(),
            runtime: self.runtime.clone(),
            result: None,
        });
        let owner = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let owner = owner.clone();
            let draft = form.clone();
            dialog
                .title(format!("{} {} 设备", mode.label(), protocol.name()))
                .width(px(430.))
                .confirm()
                .child(form.clone())
                .on_ok(move |_, _, cx| {
                    let result = draft.read(cx).channel(cx).and_then(|channel| {
                        owner.update(cx, |workspace, cx| {
                            let mut project = workspace.project.clone();
                            let selected = channel.devices[0].id.clone();
                            if matches!(mode, DeviceEditorMode::Edit) {
                                let current = project
                                    .channels
                                    .iter_mut()
                                    .find(|current| {
                                        current.devices.iter().any(|device| device.id == selected)
                                    })
                                    .context("设备所在通道已更换")?;
                                let common_settings_changed = current.timeout_ms
                                    != channel.timeout_ms
                                    || current.reconnect_ms != channel.reconnect_ms
                                    || current.offline_backoff != channel.offline_backoff;
                                let replaced = if common_settings_changed {
                                    current
                                        .devices
                                        .iter()
                                        .map(|device| device.id.clone())
                                        .collect()
                                } else {
                                    vec![selected.clone()]
                                };
                                current.name = channel.name;
                                current.timeout_ms = channel.timeout_ms;
                                current.reconnect_ms = channel.reconnect_ms;
                                current.offline_backoff = channel.offline_backoff;
                                let device = current
                                    .devices
                                    .iter_mut()
                                    .find(|device| device.id == selected)
                                    .context("设备已更换")?;
                                *device =
                                    channel.devices.into_iter().next().context("设备配置为空")?;
                                workspace.apply_project_edit(
                                    project,
                                    &replaced,
                                    None,
                                    "已更新现场设备",
                                    cx,
                                )
                            } else {
                                project.channels.push(channel);
                                workspace.apply_project_edit(
                                    project,
                                    &[],
                                    Some(selected),
                                    if matches!(mode, DeviceEditorMode::Copy) {
                                        "已复制现场设备配置"
                                    } else {
                                        "已添加现场设备"
                                    },
                                    cx,
                                )
                            }
                        })?
                    });
                    match result {
                        Ok(()) => true,
                        Err(error) => {
                            draft.update(cx, |form, cx| {
                                form.result = Some(format!("{error:#}"));
                                cx.notify();
                            });
                            false
                        }
                    }
                })
        });
    }

    pub(crate) fn add_tag_dialog(
        &mut self,
        browsed: Option<&BrowseEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_tag_editor(None, browsed, window, cx);
    }

    pub(crate) fn edit_tag_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((group, tag)) = self.device().and_then(|device| {
            device.groups.iter().find_map(|group| {
                group
                    .tags
                    .iter()
                    .find(|tag| tag.id == self.selected_tag)
                    .map(|tag| (group.name.clone(), tag.clone()))
            })
        }) else {
            self.log("请先选择 Tag");
            return;
        };
        self.open_tag_editor(Some((group, tag)), None, window, cx);
    }

    fn open_tag_editor(
        &mut self,
        existing: Option<(String, Tag)>,
        browsed: Option<&BrowseEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((device, channel)) = self.device_and_channel() else {
            self.log("请先选择设备");
            return;
        };
        let selected_id = device.id.clone();
        let tag = existing.as_ref().map(|(_, tag)| tag);
        let tag_id = tag.map(|tag| tag.id.clone());
        let editing = tag.is_some();
        let address = tag
            .map(|tag| tag.address.as_str())
            .or_else(|| browsed.map(|entry| entry.address.as_str()))
            .unwrap_or_default();
        let driver = channel.driver.clone();
        let writable_driver = self
            .registry
            .get(&driver)
            .is_ok_and(|driver| driver.info().writable);
        let allow_write = writable_driver
            && (driver != "opc-ua-client"
                || parameter(device, "security", "secure") != "local-read-only");
        let simulator_index = (driver == "simulator").then(|| {
            SIMULATOR_POINTS
                .iter()
                .position(|point| point.address == address)
                .unwrap_or(0)
        });
        let simulator_point = simulator_index.map(|index| &SIMULATOR_POINTS[index]);
        let simulator_names = simulator_index.map(|_| simulator_tag_names(device));
        let initial_name = tag
            .map(|tag| tag.name.clone())
            .or_else(|| {
                simulator_index
                    .zip(simulator_names.as_ref())
                    .map(|(index, names)| names[index].clone())
            })
            .or_else(|| browsed.and_then(|entry| entry.name.clone()))
            .unwrap_or_default();
        let group = existing
            .as_ref()
            .map(|(group, _)| group.clone())
            .or_else(|| {
                browsed
                    .filter(|entry| !entry.group_path.is_empty())
                    .map(|entry| browse_group_name(&entry.group_path))
            })
            .unwrap_or_else(|| {
                if simulator_point.is_some() {
                    "过程变量".into()
                } else {
                    "默认点组".into()
                }
            });
        let initial_kind = tag
            .map(|tag| tag.data_type)
            .or_else(|| browsed.and_then(|entry| entry.data_type))
            .or_else(|| {
                device
                    .tags()
                    .find(|tag| tag.address == address)
                    .map(|tag| tag.data_type)
            })
            .unwrap_or(DataType::Int32);

        let form = cx.new(|cx| TagDraft {
            name: input(initial_name, window, cx),
            source: match simulator_index.zip(simulator_names) {
                Some((selected, suggested_names)) => TagSource::Simulator {
                    selected,
                    suggested_names,
                },
                None => TagSource::Manual {
                    driver,
                    address: input(address.to_owned(), window, cx),
                    kind: input(format!("{initial_kind:?}"), window, cx),
                    allow_write,
                    writable: allow_write && tag.is_some_and(|tag| tag.access == Access::ReadWrite),
                },
            },
            group: input(group, window, cx),
            scan: input(
                tag.and_then(|tag| tag.scan_ms)
                    .map(|period| period.to_string())
                    .unwrap_or_default(),
                window,
                cx,
            ),
            unit: input(
                tag.map_or_else(
                    || simulator_point.map_or("", |point| point.unit),
                    |tag| tag.unit.as_str(),
                )
                .to_owned(),
                window,
                cx,
            ),
            description: input(
                tag.map_or_else(
                    || simulator_point.map_or("", |point| point.description),
                    |tag| tag.description.as_str(),
                )
                .to_owned(),
                window,
                cx,
            ),
            scaling: ScalingDraft::new(tag.and_then(|tag| tag.scaling), window, cx),
            active_tab: 0,
            error: None,
        });
        let owner = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let owner = owner.clone();
            let selected = selected_id.clone();
            let draft = form.clone();
            let tag_id = tag_id.clone();
            dialog
                .title(if editing { "编辑 Tag" } else { "添加 Tag" })
                .width(px(435.))
                .confirm()
                .child(form.clone())
                .on_ok(move |_, _, cx| {
                    let result: Result<()> = (|| {
                        let (group, tag) = draft.read(cx).configured_tag(tag_id.as_deref(), cx)?;
                        owner.update(cx, |workspace, cx| {
                            let mut project = workspace.project.clone();
                            let device = project
                                .channels
                                .iter_mut()
                                .flat_map(|channel| &mut channel.devices)
                                .find(|device| device.id == selected)
                                .context("设备已更换")?;
                            let id = tag.id.clone();
                            device.put_tag(&group, tag);
                            workspace.apply_project_edit(
                                project,
                                std::slice::from_ref(&selected),
                                None,
                                if editing {
                                    "已更新 Tag"
                                } else {
                                    "已添加 Tag"
                                },
                                cx,
                            )?;
                            workspace.select_visible_tag(id, cx);
                            Ok(())
                        })?
                    })();
                    match result {
                        Ok(()) => true,
                        Err(error) => {
                            draft.update(cx, |form, cx| {
                                form.error = Some(format!("{error:#}"));
                                cx.notify();
                            });
                            false
                        }
                    }
                })
        });
    }
}

impl Workspace {
    pub(crate) fn browse_tags(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((device, channel)) = self.device_and_channel() else {
            self.log("请先选择设备");
            return;
        };
        if channel.driver == "simulator" {
            self.add_tag_dialog(None, window, cx);
            return;
        }
        let local_hint = match channel.driver.as_str() {
            "modbus-tcp" | "modbus-rtu" => {
                Some("请选择已配置地址，或在添加 Tag 时按设备点表填写零基偏移。")
            }
            "siemens-s7" => Some("请选择已配置地址，或按 PLC 工程填写绝对地址，例如 DB1.DBW2。"),
            "mitsubishi-mc" => Some("请选择已配置地址，或按 PLC 工程填写设备地址，例如 D100。"),
            "custom-tcp" | "custom-serial" => {
                Some("请选择已配置地址，或按固定响应报文填写字节和位偏移。")
            }
            _ => None,
        };
        if let Some(hint) = local_hint {
            let addresses: Vec<_> = device
                .tags()
                .map(|tag| BrowseEntry::from(tag.address.clone()))
                .collect();
            self.show_addresses(addresses, hint, window, cx);
            return;
        }
        let request = self
            .acquisition
            .as_ref()
            .context("请先启动采集")
            .and_then(|acquisition| acquisition.browse(&device.id));
        let request = match request {
            Ok(request) => request,
            Err(error) => {
                self.log(format!("浏览地址失败 · {error:#}"));
                return;
            }
        };
        self.busy = true;
        let handle = window.window_handle();
        cx.spawn(async move |owner, cx| {
            let result = request
                .await
                .context("设备未返回浏览结果")
                .and_then(|result| result);
            let _ = handle.update(cx, |_, window, cx| {
                let _ = owner.update(cx, |workspace, cx| {
                    workspace.busy = false;
                    match result {
                        Ok(addresses) => workspace.show_addresses(
                            addresses,
                            "选择节点后确认 Tag 名称和类型。",
                            window,
                            cx,
                        ),
                        Err(error) => workspace.log(format!("浏览地址失败 · {error:#}")),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn show_addresses(
        &self,
        mut addresses: Vec<BrowseEntry>,
        hint: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(device) = self.device() else {
            return;
        };
        let device_id = device.id.clone();
        let mut existing = HashMap::new();
        for tag in device.tags() {
            *existing.entry(tag.address.clone()).or_insert(0) += 1;
        }
        addresses.sort_unstable_by(|left, right| left.address.cmp(&right.address));
        addresses.dedup_by(|left, right| left.address == right.address);
        let owner = cx.weak_entity();
        let browser = cx.new(|cx| {
            let search = input("", window, cx);
            cx.subscribe(
                &search,
                |_: &mut AddressBrowser, _, _: &gpui_component::input::InputEvent, cx| cx.notify(),
            )
            .detach();
            let branches = browse_branches(&addresses);
            let selector = (branches.len() > 1).then(|| {
                let selector = cx.new(|cx| {
                    SelectState::new(
                        SearchableVec::new(branches),
                        Some(IndexPath::default()),
                        window,
                        cx,
                    )
                    .searchable(true)
                });
                cx.subscribe(&selector, |browser: &mut AddressBrowser, _, event, cx| {
                    let SelectEvent::Confirm(path) = event;
                    browser.selected_branch = path.clone().unwrap_or_default();
                    cx.notify();
                })
                .detach();
                selector
            });
            AddressBrowser {
                addresses,
                search,
                hint,
                owner,
                device_id,
                existing,
                selector,
                selected_branch: Vec::new(),
                selected: HashSet::new(),
                batch: false,
                update_existing: false,
                error: None,
            }
        });
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title("设备地址")
                .width(px(590.))
                .alert()
                .child(browser.clone())
        });
    }
}

#[derive(Clone)]
struct BrowseBranch {
    path: Vec<String>,
    title: SharedString,
}

impl SelectItem for BrowseBranch {
    type Value = Vec<String>;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.path
    }
}

fn browse_group_name(path: &[String]) -> String {
    path.iter()
        .map(|segment| segment.replace('\\', "\\\\").replace('/', "\\/"))
        .collect::<Vec<_>>()
        .join(" / ")
}

fn browse_branches(addresses: &[BrowseEntry]) -> Vec<BrowseBranch> {
    let paths: BTreeSet<_> = addresses
        .iter()
        .flat_map(|entry| (1..=entry.group_path.len()).map(|depth| &entry.group_path[..depth]))
        .collect();
    std::iter::once(BrowseBranch {
        path: Vec::new(),
        title: "全部分支".into(),
    })
    .chain(paths.into_iter().map(|path| BrowseBranch {
        path: path.to_vec(),
        title: browse_group_name(path).into(),
    }))
    .collect()
}

struct AddressBrowser {
    addresses: Vec<BrowseEntry>,
    search: Entity<InputState>,
    hint: &'static str,
    owner: WeakEntity<Workspace>,
    device_id: String,
    existing: HashMap<String, usize>,
    selector: Option<Entity<SelectState<SearchableVec<BrowseBranch>>>>,
    selected_branch: Vec<String>,
    selected: HashSet<usize>,
    batch: bool,
    update_existing: bool,
    error: FormResult,
}

fn apply_browsed_tags<'a>(
    device: &mut Device,
    entries: impl Iterator<Item = &'a BrowseEntry>,
    update_existing: bool,
) -> (usize, usize) {
    let mut positions = HashMap::new();
    for (group_index, group) in device.groups.iter().enumerate() {
        for (tag_index, tag) in group.tags.iter().enumerate() {
            positions
                .entry(tag.address.clone())
                .and_modify(|position| *position = None)
                .or_insert(Some((group_index, tag_index)));
        }
    }
    let mut additions: std::collections::BTreeMap<String, Vec<Tag>> = Default::default();
    let mut added = 0;
    let mut updated = 0;
    for entry in entries {
        let Some(kind) = entry.data_type else {
            continue;
        };
        let name = entry
            .name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(&entry.address);
        match positions.get(&entry.address) {
            None => {
                let group = if entry.group_path.is_empty() {
                    "浏览导入".to_owned()
                } else {
                    browse_group_name(&entry.group_path)
                };
                additions.entry(group).or_default().push(Tag::new(
                    name.into(),
                    entry.address.clone(),
                    kind,
                    Access::ReadOnly,
                ));
                positions.insert(entry.address.clone(), None);
                added += 1;
            }
            Some(Some((group_index, tag_index))) if update_existing => {
                let existing = &mut device.groups[*group_index].tags[*tag_index];
                existing.name = name.into();
                existing.data_type = kind;
                updated += 1;
            }
            _ => {}
        }
    }
    for (name, tags) in additions {
        if let Some(group) = device.groups.iter_mut().find(|group| group.name == name) {
            group.tags.extend(tags);
        } else {
            device.groups.push(wirehub_core::TagGroup { name, tags });
        }
    }
    (added, updated)
}

impl AddressBrowser {
    fn import_selected(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_empty() {
            return;
        }
        let result = self
            .owner
            .update(cx, |workspace, cx| {
                let mut project = workspace.project.clone();
                let device = project
                    .channels
                    .iter_mut()
                    .flat_map(|channel| &mut channel.devices)
                    .find(|device| device.id == self.device_id)
                    .context("设备已更换")?;
                let entries = self
                    .addresses
                    .iter()
                    .enumerate()
                    .filter_map(|(index, entry)| self.selected.contains(&index).then_some(entry));
                let (added, updated) = apply_browsed_tags(device, entries, self.update_existing);
                ensure!(added + updated > 0, "所选地址没有可导入或可更新的 Tag");
                workspace.apply_project_edit(
                    project,
                    std::slice::from_ref(&self.device_id),
                    None,
                    &format!("已导入浏览结果 · 新增 {added} 个只读 Tag · 更新 {updated} 个 Tag"),
                    cx,
                )
            })
            .and_then(|result| result);
        match result {
            Ok(()) => window.close_dialog(cx),
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                cx.notify();
            }
        }
    }

    fn can_import(&self, entry: &BrowseEntry) -> bool {
        entry.data_type.is_some()
            && match self.existing.get(&entry.address) {
                None => true,
                Some(1) => self.update_existing,
                _ => false,
            }
    }

    fn row(&self, index: usize, cx: &Context<Self>) -> impl IntoElement + use<> {
        let entry = &self.addresses[index];
        let mut label = entry.name.as_ref().map_or_else(
            || entry.address.clone(),
            |name| format!("{name} · {}", entry.address),
        );
        if !entry.group_path.is_empty() {
            label = format!("{} / {label}", browse_group_name(&entry.group_path));
        }
        let hover = cx.theme().list_hover;
        let row = div()
            .id(index)
            .w_full()
            .h(px(27.))
            .px(px(8.))
            .flex()
            .items_center()
            .truncate()
            .hover(move |row| row.bg(hover));
        if self.batch {
            let state = match self.existing.get(&entry.address) {
                Some(1) => "（已存在）",
                Some(_) => "（多个现有 Tag）",
                None => "",
            };
            return row.child(
                Checkbox::new("import-address")
                    .label(format!("{label}{state}"))
                    .disabled(!self.can_import(entry))
                    .checked(self.selected.contains(&index))
                    .on_click(cx.listener(move |browser, checked, _, cx| {
                        if *checked {
                            browser.selected.insert(index);
                        } else {
                            browser.selected.remove(&index);
                        }
                        cx.notify();
                    })),
            );
        }
        row.cursor_pointer()
            .child(label)
            .on_click(cx.listener(move |browser, _, window, cx| {
                let entry = &browser.addresses[index];
                window.close_dialog(cx);
                let _ = browser.owner.update(cx, |workspace, cx| {
                    workspace.add_tag_dialog(Some(entry), window, cx)
                });
            }))
    }
}

impl Render for AddressBrowser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = get(&self.search, cx).to_lowercase();
        let filtered: Vec<_> = self
            .addresses
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                if !entry.group_path.starts_with(&self.selected_branch) {
                    return None;
                }
                let matches = entry.address.to_lowercase().contains(&query)
                    || entry
                        .name
                        .as_ref()
                        .is_some_and(|name| name.to_lowercase().contains(&query))
                    || entry
                        .group_path
                        .iter()
                        .any(|segment| segment.to_lowercase().contains(&query));
                matches.then_some(index)
            })
            .collect();
        let count = filtered.len();
        let selectable: Vec<_> = filtered
            .iter()
            .copied()
            .filter(|index| self.can_import(&self.addresses[*index]))
            .collect();
        div()
            .flex()
            .flex_col()
            .gap(px(7.))
            .child(self.hint)
            .child(field("筛选名称、分支或地址", &self.search))
            .when_some(self.selector.as_ref(), |view, selector| {
                view.child(div().child("浏览分支").child(Select::new(selector)))
            })
            .when(
                self.addresses.iter().any(|entry| entry.data_type.is_some()),
                |browser| {
                    browser.child(
                        Checkbox::new("address-batch-mode")
                            .label("批量选择")
                            .checked(self.batch)
                            .on_click(cx.listener(|browser, checked, _, cx| {
                                browser.batch = *checked;
                                browser.error = None;
                                cx.notify();
                            })),
                    )
                },
            )
            .when(self.batch, |view| {
                view.child(
                    Checkbox::new("update-existing-addresses")
                        .label("更新唯一匹配地址的名称和类型")
                        .checked(self.update_existing)
                        .on_click(cx.listener(|browser, checked, _, cx| {
                            browser.update_existing = *checked;
                            if !*checked {
                                browser.selected.retain(|index| {
                                    !browser
                                        .existing
                                        .contains_key(&browser.addresses[*index].address)
                                });
                            }
                            cx.notify();
                        })),
                )
            })
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{count} 个匹配地址")),
            )
            .child(
                uniform_list(
                    "device-address-list",
                    count,
                    cx.processor(move |browser, range: std::ops::Range<usize>, _, cx| {
                        range.map(|row| browser.row(filtered[row], cx)).collect()
                    }),
                )
                .w_full()
                .h(px(210.)),
            )
            .when(self.batch, |browser| {
                browser.child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(
                            Button::new("select-visible-addresses")
                                .label("全选筛选结果")
                                .disabled(selectable.is_empty())
                                .on_click(cx.listener(move |browser, _, _, cx| {
                                    browser.selected.extend(selectable.iter().copied());
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("clear-address-selection")
                                .label("清空选择")
                                .disabled(self.selected.is_empty())
                                .on_click(cx.listener(|browser, _, _, cx| {
                                    browser.selected.clear();
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("apply-browsed-tags")
                                .label(format!("导入所选 {} 项", self.selected.len()))
                                .disabled(self.selected.is_empty())
                                .on_click(cx.listener(Self::import_selected)),
                        ),
                )
            })
            .children(
                self.error
                    .as_ref()
                    .map(|error| div().text_color(cx.theme().danger).child(error.clone())),
            )
    }
}

#[cfg(test)]
mod browse_import_tests {
    use super::apply_browsed_tags;
    use wirehub_core::{Access, BrowseEntry, DataType, Device, Tag};

    #[test]
    fn imports_branch_paths_and_updates_only_unambiguous_addresses() {
        let mut device = Device {
            id: "test".into(),
            name: "测试设备".into(),
            address: "local".into(),
            parameters: Default::default(),
            scan_ms: 500,
            scan_mode: Default::default(),
            groups: Vec::new(),
        };
        let unique = Tag::new(
            "旧名称".into(),
            "existing".into(),
            DataType::Int32,
            Access::ReadWrite,
        );
        let unique_id = unique.id.clone();
        device.put_tag("原有点组", unique);
        for name in ["别名一", "别名二"] {
            device.put_tag(
                "原有点组",
                Tag::new(
                    name.into(),
                    "alias".into(),
                    DataType::Int32,
                    Access::ReadOnly,
                ),
            );
        }
        let entry = |address: &str| BrowseEntry {
            address: address.into(),
            name: Some("上游名称".into()),
            data_type: Some(DataType::UInt32),
            group_path: vec!["工段/一".into(), "设备".into()],
        };
        let entries = [entry("new"), entry("existing"), entry("alias")];
        assert_eq!(
            apply_browsed_tags(&mut device, entries.iter(), false),
            (1, 0)
        );
        assert_eq!(device.groups[1].name, r"工段\/一 / 设备");
        assert_eq!(device.groups[1].tags[0].access, Access::ReadOnly);
        assert_eq!(
            apply_browsed_tags(&mut device, entries[1..].iter(), true),
            (0, 1)
        );
        let updated = &device.groups[0].tags[0];
        assert_eq!(updated.id, unique_id);
        assert_eq!(updated.name, "上游名称");
        assert_eq!(updated.data_type, DataType::UInt32);
        assert_eq!(updated.access, Access::ReadWrite);
        assert_eq!(device.groups[0].tags[1].name, "别名一");
        assert_eq!(device.groups[0].tags[2].name, "别名二");
    }
}
