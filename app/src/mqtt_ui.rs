use crate::workspace::Workspace;
use anyhow::{Context as _, Result};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, WindowExt,
    checkbox::Checkbox,
    input::{Input, InputState},
};
use wirehub_core::MqttConfig;
use wirehub_mqtt::{MqttConnectionState, MqttPublisher, validate_config};

#[derive(Default)]
pub struct MqttWorkspace {
    publisher: Option<MqttPublisher>,
    state: Option<MqttConnectionState>,
}

impl MqttWorkspace {
    pub fn label(&self) -> &'static str {
        match self.state {
            Some(MqttConnectionState::Connected) => "MQTT 在线",
            Some(MqttConnectionState::Connecting) => "MQTT 连接中",
            Some(MqttConnectionState::Retrying) => "MQTT 等待重连",
            _ => "MQTT 已停止",
        }
    }
}

struct MqttDraft {
    enabled: bool,
    tls: bool,
    host: Entity<InputState>,
    port: Entity<InputState>,
    client_id: Entity<InputState>,
    topic_prefix: Entity<InputState>,
    interval: Entity<InputState>,
    username: Entity<InputState>,
    password_env: Entity<InputState>,
    error: Option<String>,
}

impl MqttDraft {
    fn new(config: MqttConfig, window: &mut Window, cx: &mut App) -> Self {
        let mut input =
            |value: String| cx.new(|cx| InputState::new(window, cx).default_value(value));
        Self {
            enabled: config.enabled,
            tls: config.tls,
            host: input(config.host),
            port: input(config.port.to_string()),
            client_id: input(config.client_id),
            topic_prefix: input(config.topic_prefix),
            interval: input(config.publish_interval_ms.to_string()),
            username: input(config.username.unwrap_or_default()),
            password_env: input(config.password_env.unwrap_or_default()),
            error: None,
        }
    }

    fn config(&self, cx: &App) -> Result<MqttConfig> {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let optional = |input: &Entity<InputState>| {
            let value = text(input);
            (!value.is_empty()).then_some(value)
        };
        let config = MqttConfig {
            enabled: self.enabled,
            tls: self.tls,
            host: text(&self.host),
            port: text(&self.port).parse().context("端口必须为整数")?,
            client_id: text(&self.client_id),
            topic_prefix: text(&self.topic_prefix),
            publish_interval_ms: text(&self.interval)
                .parse()
                .context("发布间隔必须为毫秒整数")?,
            username: self.tls.then(|| optional(&self.username)).flatten(),
            password_env: self.tls.then(|| optional(&self.password_env)).flatten(),
        };
        validate_config(&config)?;
        Ok(config)
    }
}

fn field(label: &'static str, input: &Entity<InputState>) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap(px(3.))
        .child(label)
        .child(Input::new(input))
}

impl Render for MqttDraft {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let max_height = (window.viewport_size().height - px(165.)).max(px(180.));
        div()
            .id("mqtt-settings")
            .flex()
            .flex_col()
            .max_h(max_height)
            .overflow_y_scroll()
            .gap(px(9.))
            .child(
                Checkbox::new("mqtt-enabled")
                    .label("允许发布")
                    .checked(self.enabled)
                    .on_click(cx.listener(|draft, value, _, cx| {
                        draft.enabled = *value;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(field("Broker 主机名或 IP", &self.host))
                    .child(div().w(px(100.)).child(field("端口", &self.port))),
            )
            .child(
                Checkbox::new("mqtt-tls")
                    .label("使用 TLS")
                    .checked(self.tls)
                    .on_click(cx.listener(|draft, value, _, cx| {
                        draft.tls = *value;
                        cx.notify();
                    })),
            )
            .when(self.tls, |form| {
                form.child(field("用户名（可选）", &self.username))
                    .child(field("口令环境变量名（可选）", &self.password_env))
            })
            .when(!self.tls, |form| {
                form.child("明文连接仅允许本机回环地址，使用匿名身份。")
            })
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(field("客户端 ID", &self.client_id))
                    .child(field("发布间隔（ms）", &self.interval)),
            )
            .child(field("主题前缀", &self.topic_prefix))
            .children(
                self.error
                    .as_ref()
                    .map(|error| div().text_color(cx.theme().danger).child(error.clone())),
            )
    }
}

impl Workspace {
    pub(crate) fn configure_mqtt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mqtt.publisher.is_some() {
            self.log("请先停止 MQTT 发布，再编辑发布设置");
            return;
        }
        let config = self.project.mqtt.clone().unwrap_or_default();
        let draft = cx.new(|cx| MqttDraft::new(config, window, cx));
        let owner = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let owner = owner.clone();
            let draft = draft.clone();
            dialog
                .title("MQTT 发布设置")
                .width(px(450.))
                .confirm()
                .child(draft.clone())
                .on_ok(move |_, _, cx| match draft.read(cx).config(cx) {
                    Ok(config) => owner
                        .update(cx, |workspace, cx| {
                            workspace.project.mqtt = Some(config);
                            workspace.dirty = true;
                            workspace.log("已更新 MQTT 发布设置");
                            cx.notify();
                        })
                        .is_ok(),
                    Err(error) => {
                        draft.update(cx, |form, cx| {
                            form.error = Some(format!("{error:#}"));
                            cx.notify();
                        });
                        false
                    }
                })
        });
    }

    pub(crate) fn toggle_mqtt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mqtt.publisher.is_some() {
            self.stop_mqtt("MQTT 发布已停止");
            return;
        }
        let Some(config) = self.project.mqtt.clone() else {
            self.configure_mqtt(window, cx);
            return;
        };
        if !config.enabled {
            self.log("请先在 MQTT 发布设置中选择「允许发布」");
            return;
        }
        let Some(acquisition) = &self.acquisition else {
            self.log("请先启动设备采集，再启动 MQTT 发布");
            return;
        };
        let access = acquisition.access();
        let project = self.project.clone();
        let runtime = self.runtime.clone();
        self.busy = true;
        let task = self
            .runtime
            .spawn(async move { MqttPublisher::start(&runtime, &config, &project, access) });
        cx.spawn(async move |owner, cx| {
            let result = task
                .await
                .context("MQTT 启动任务异常")
                .and_then(|outcome| outcome);
            let _ = owner.update(cx, |workspace, cx| {
                workspace.busy = false;
                match result {
                    Ok(publisher) => {
                        workspace.log("MQTT 发布任务已启动");
                        workspace.mqtt.publisher = Some(publisher);
                        workspace.refresh_mqtt_status(cx);
                    }
                    Err(error) => workspace.log(format!("MQTT 启动失败 · {error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn stop_mqtt(&mut self, message: &str) {
        if self.mqtt.publisher.take().is_some() {
            self.mqtt.state = None;
            self.log(message);
        }
    }

    pub(crate) fn refresh_mqtt_status(&mut self, cx: &mut Context<Self>) {
        let Some(publisher) = &self.mqtt.publisher else {
            return;
        };
        let status = publisher.status();
        if self.mqtt.state.as_ref() == Some(&status.state) {
            return;
        }
        self.mqtt.state = Some(status.state);
        let mut message = self.mqtt.label().to_owned();
        if let Some(error) = status.last_error {
            message.push_str(" · ");
            message.push_str(&error);
        }
        self.log(message);
        cx.notify();
    }
}
