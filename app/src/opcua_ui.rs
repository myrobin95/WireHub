use crate::workspace::Workspace;
use anyhow::{Context as _, Result, ensure};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, WindowExt,
    checkbox::Checkbox,
    input::{Input, InputState},
};
use std::path::PathBuf;
use wirehub_core::{Acquisition, OpcUaConfig, OpcUaSecurity};
use wirehub_opcua::{Credentials, DataBridge, Endpoint};

#[derive(Default)]
pub struct OpcUaWorkspace {
    bridge: DataBridge,
    endpoint: Option<Endpoint>,
}

impl OpcUaWorkspace {
    pub(crate) fn has_endpoint(&self) -> bool {
        self.endpoint.is_some()
    }

    pub fn url(&self) -> Option<&str> {
        self.endpoint
            .as_ref()
            .filter(|endpoint| !endpoint.is_finished())
            .map(Endpoint::url)
    }

    pub fn sync(&self, acquisition: Option<&Acquisition>) {
        self.bridge
            .set_acquisition(acquisition.map(Acquisition::access));
    }
}

struct EndpointDraft {
    address: Entity<InputState>,
    security: OpcUaSecurity,
    publish_diagnostics: bool,
    error: Option<String>,
}

impl Render for EndpointDraft {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let secure = self.security == OpcUaSecurity::SignAndEncrypt;
        div()
            .flex()
            .flex_col()
            .gap(px(7.))
            .child("监听 IP 和端口")
            .child(Input::new(&self.address))
            .child(
                Checkbox::new("ua-secure")
                    .label("签名并加密（Basic256Sha256）")
                    .checked(secure)
                    .on_click(cx.listener(|draft, checked, _, cx| {
                        draft.security = if *checked {
                            OpcUaSecurity::SignAndEncrypt
                        } else {
                            OpcUaSecurity::LocalReadOnly
                        };
                        draft.error = None;
                        cx.notify();
                    })),
            )
            .child(
                Checkbox::new("ua-publish-diagnostics")
                    .label("发布设备只读通信统计")
                    .checked(self.publish_diagnostics)
                    .on_click(cx.listener(|draft, checked, _, cx| {
                        draft.publish_diagnostics = *checked;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(if secure {
                        "客户端证书必须在信任目录中。读者和操作员口令从本机进程环境读取。"
                    } else {
                        "本机模式允许匿名读取和订阅，仅监听回环地址。"
                    }),
            )
            .children(
                self.error
                    .as_ref()
                    .map(|error| div().text_color(cx.theme().danger).child(error.clone())),
            )
    }
}

impl Workspace {
    pub(crate) fn configure_ua(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ua.has_endpoint() {
            self.log("请先停止 OPC UA Server，再编辑端点设置");
            return;
        }
        let previous = self.project.opc_ua.clone().unwrap_or_default();
        let address =
            cx.new(|cx| InputState::new(window, cx).default_value(previous.endpoint.to_string()));
        let draft = cx.new(|_| EndpointDraft {
            address,
            security: previous.security,
            publish_diagnostics: previous.publish_diagnostics,
            error: None,
        });
        let owner = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let draft_for_save = draft.clone();
            let owner = owner.clone();
            let base = previous.clone();
            dialog
                .title("OPC UA Server 设置")
                .width(px(405.))
                .confirm()
                .child(draft.clone())
                .on_ok(move |_, _, cx| {
                    let form = draft_for_save.read(cx);
                    let result = form
                        .address
                        .read(cx)
                        .value()
                        .trim()
                        .parse()
                        .context("请输入有效的 IP:端口")
                        .and_then(|endpoint| {
                            let config = OpcUaConfig {
                                endpoint,
                                security: form.security,
                                publish_diagnostics: form.publish_diagnostics,
                                ..base.clone()
                            };
                            config.validate()?;
                            Ok(config)
                        });
                    match result {
                        Ok(config) => owner
                            .update(cx, |workspace, cx| {
                                workspace.project.opc_ua = Some(config);
                                workspace.dirty = true;
                                workspace.log("已更新 OPC UA Server 设置");
                                cx.notify();
                            })
                            .is_ok(),
                        Err(error) => {
                            draft_for_save.update(cx, |form, cx| {
                                form.error = Some(format!("{error:#}"));
                                cx.notify();
                            });
                            false
                        }
                    }
                })
        });
    }

    pub(crate) fn toggle_ua(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(endpoint) = self.ua.endpoint.take() {
            self.finish_ua(endpoint, cx);
            return;
        }
        if self.project.opc_ua.is_none() {
            self.configure_ua(window, cx);
            return;
        }
        let pki = match self.ua_pki() {
            Ok(path) => path,
            Err(error) => {
                self.log(format!("无法确定 OPC UA 证书目录 · {error:#}"));
                return;
            }
        };
        self.ua.sync(self.acquisition.as_ref());
        let project = self.project.clone();
        let bridge = self.ua.bridge.clone();
        self.busy = true;
        let task = self.runtime.spawn(async move {
            Endpoint::start(project, bridge, pki, Credentials::from_environment()).await
        });
        cx.spawn(async move |entity, cx| {
            let result = task
                .await
                .context("OPC UA 启动任务异常")
                .and_then(|outcome| outcome);
            let _ = entity.update(cx, |workspace, cx| {
                workspace.busy = false;
                match result {
                    Ok(endpoint) => {
                        workspace.log(format!("OPC UA Server 已启动 · {}", endpoint.url()));
                        workspace.ua.endpoint = Some(endpoint);
                    }
                    Err(error) => workspace.log(format!("OPC UA Server 启动失败 · {error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_ua(&mut self, endpoint: Endpoint, cx: &mut Context<Self>) {
        self.busy = true;
        let task = self.runtime.spawn(endpoint.shutdown());
        cx.spawn(async move |entity, cx| {
            let result = task
                .await
                .context("OPC UA 停止任务异常")
                .and_then(|outcome| outcome);
            let _ = entity.update(cx, |workspace, cx| {
                workspace.busy = false;
                match result {
                    Ok(()) => workspace.log("OPC UA Server 已停止"),
                    Err(error) => workspace.log(format!("OPC UA Server 结束 · {error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn ua_closed(&mut self, cx: &mut Context<Self>) {
        if !self.busy
            && self.ua.endpoint.as_ref().is_some_and(Endpoint::is_finished)
            && let Some(endpoint) = self.ua.endpoint.take()
        {
            self.finish_ua(endpoint, cx);
        }
    }

    pub(crate) fn ua_project_changed(&mut self) {
        if self.ua.endpoint.take().is_some() {
            self.log("项目结构已变化，OPC UA Server 已关闭，请重新启动以更新节点");
        }
    }

    fn ua_pki(&self) -> Result<PathBuf> {
        let config = self.project.opc_ua.as_ref().context("请先配置 OPC UA")?;
        let app_data = std::env::var_os("LOCALAPPDATA").context("当前用户没有 LOCALAPPDATA")?;
        Ok(PathBuf::from(app_data)
            .join("WireHub")
            .join("pki")
            .join(config.namespace_id.to_string()))
    }

    fn client_pki(&self) -> Result<PathBuf> {
        if let Some((device, channel)) = self.device_and_channel()
            && channel.driver == "opc-ua-client"
            && let Some(directory) = device
                .parameters
                .get("pki_dir")
                .and_then(|value| value.as_str())
            && !directory.is_empty()
        {
            return Ok(directory.into());
        }
        wirehub_opcua::ua_client::default_pki()
    }

    pub(crate) fn trust_ua_certificate(&mut self, for_client: bool, cx: &mut Context<Self>) {
        let location = if for_client {
            self.client_pki()
        } else {
            self.ua_pki()
        };
        let pki = match location {
            Ok(path) => path,
            Err(error) => {
                self.log(format!("无法确定 OPC UA 证书目录 · {error:#}"));
                return;
            }
        };
        self.busy = true;
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(if for_client {
                "选择已核实的 OPC UA 服务器 DER 公共证书".into()
            } else {
                "选择已核实的 OPC UA 客户端 DER 公共证书".into()
            }),
        });
        cx.spawn(async move |owner, cx| {
            let result: Result<_> = async {
                let Some(source) = picker.await??.and_then(|paths| paths.into_iter().next()) else {
                    return Ok(None);
                };
                cx.background_executor()
                    .spawn(async move {
                        wirehub_opcua::trust_client_certificate(&pki, &source).map(Some)
                    })
                    .await
            }
            .await;
            let _ = owner.update(cx, |workspace, cx| {
                workspace.busy = false;
                match result {
                    Ok(Some(name)) => workspace.log(format!("已加入 OPC UA 信任列表 · {name}")),
                    Ok(None) => {}
                    Err(error) => workspace.log(format!("导入 OPC UA 证书失败 · {error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn show_ua_certificates(&mut self, for_client: bool, cx: &mut Context<Self>) {
        if for_client {
            let pki = match self.client_pki() {
                Ok(pki) => pki,
                Err(error) => {
                    self.log(format!("打开 OPC UA Client 证书目录失败 · {error:#}"));
                    return;
                }
            };
            self.log("正在准备 OPC UA Client 证书目录");
            self.busy = true;
            let prepared = self
                .runtime
                .spawn(wirehub_opcua::ua_client::prepare_pki(pki.clone()));
            cx.spawn(async move |owner, cx| {
                let outcome = prepared
                    .await
                    .context("证书生成任务异常")
                    .and_then(|result| result);
                let _ = owner.update(cx, |workspace, cx| {
                    workspace.busy = false;
                    match outcome {
                        Ok(()) => cx.open_with_system(&pki),
                        Err(error) => {
                            workspace.log(format!("准备 OPC UA Client 证书失败 · {error:#}"))
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        match self.ua_pki().and_then(|path| {
            ensure!(path.is_dir(), "请先启动一个安全端点以生成证书目录");
            Ok(path)
        }) {
            Ok(path) => cx.open_with_system(&path),
            Err(error) => self.log(format!("打开 OPC UA 证书目录失败 · {error:#}")),
        }
    }
}
