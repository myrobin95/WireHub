use crate::workspace::Workspace;
use anyhow::{Context as _, Result};
use gpui::{prelude::*, *};
use gpui_component::{ActiveTheme, WindowExt, button::Button};
use wirehub_plugin::PluginStore;

impl Workspace {
    pub(crate) fn install_plugin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = match PluginStore::for_user() {
            Ok(store) => store,
            Err(error) => {
                self.log(format!("插件目录不可用 · {error:#}"));
                return;
            }
        };
        self.busy = true;
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择第三方插件的 plugin.json".into()),
        });
        let handle = window.window_handle();
        cx.spawn(async move |owner, cx| {
            let selected: Result<_> = async { Ok(picker.await??.and_then(|paths| paths.into_iter().next())) }.await;
            let approval = match selected {
                Ok(Some(path)) => handle.update(cx, |_, window, cx| {
                    let question = window.prompt(
                        PromptLevel::Warning, "安装或更新第三方协议插件",
                        Some("动态库会在 WireHub 下次启动时以当前用户权限运行。请确认该清单和动态库来自可信发布者。"),
                        &["取消", "安装"], cx,
                    );
                    (path, question)
                }).ok(),
                Ok(None) => None,
                Err(error) => {
                    let _ = owner.update(cx, |workspace, _| workspace.log(format!("选择插件失败 · {error:#}")));
                    None
                }
            };
            let result = if let Some((path, answer)) = approval {
                if answer.await == Ok(1) {
                    Some(cx.background_executor().spawn(async move { store.install(&path) }).await)
                } else { None }
            } else { None };
            let _ = owner.update(cx, |workspace, cx| {
                workspace.busy = false;
                match result {
                    Some(Ok(id)) => workspace.log(format!("插件 {id} 已安装，重启后生效")),
                    Some(Err(error)) => workspace.log(format!("插件安装失败 · {error:#}")),
                    None => {}
                }
                cx.notify();
            });
        }).detach();
    }

    pub(crate) fn show_plugins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let drivers: Vec<_> = self
            .registry
            .drivers()
            .map(|driver| {
                format!(
                    "{}  ·  {}  ·  {}",
                    driver.name,
                    driver.key,
                    if driver.writable { "读写" } else { "只读" }
                )
            })
            .collect();
        let store = PluginStore::for_user().ok();
        let faults = self.plugin_faults.clone();
        let form = cx.new(|_| PluginPanel {
            owner,
            drivers,
            store,
            faults,
        });
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title("协议驱动与插件")
                .width(px(580.))
                .alert()
                .child(form.clone())
        });
    }
}

struct PluginPanel {
    owner: WeakEntity<Workspace>,
    drivers: Vec<String>,
    store: Option<PluginStore>,
    faults: Vec<String>,
}

impl Render for PluginPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entries = self
            .store
            .as_ref()
            .map(PluginStore::entries)
            .unwrap_or_default();
        let mut body = div()
            .id("plugin-list")
            .max_h(px(320.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(7.))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("当前已加载"))
            .children(
                self.drivers
                    .iter()
                    .cloned()
                    .map(|description| div().child(description)),
            );
        if !entries.is_empty() {
            body = body.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("磁盘安装记录（重启生效）"),
            );
        }
        for entry in entries {
            let label = if entry.enabled { "禁用" } else { "启用" };
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(7.))
                    .child(div().child(entry.label))
                    .child(
                        Button::new(SharedString::from(entry.id.clone()))
                            .label(label)
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                let result =
                                    panel.store.as_ref().context("插件目录不可用").and_then(
                                        |store| store.set_enabled(&entry.id, !entry.enabled),
                                    );
                                let _ = panel.owner.update(cx, |workspace, cx| {
                                    workspace.log(match result {
                                        Ok(()) => format!(
                                            "已更改插件 {} 的启用状态，重启后生效",
                                            entry.id
                                        ),
                                        Err(error) => format!("插件设置失败 · {error:#}"),
                                    });
                                    cx.notify();
                                });
                                cx.notify();
                            })),
                    ),
            );
        }
        if !self.faults.is_empty() {
            body = body.child(div().font_weight(FontWeight::SEMIBOLD).child("加载错误"));
            body = body.children(
                self.faults
                    .iter()
                    .cloned()
                    .map(|fault| div().text_color(cx.theme().danger).child(fault)),
            );
        }
        body
    }
}
