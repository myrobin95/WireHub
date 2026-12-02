#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod context_actions;
mod diagnostics;
mod log_time;
mod menu;
mod mqtt_ui;
mod opcua_ui;
mod plugin_ui;
mod project_editor;
mod project_import;
mod tag_table;
mod theme;
mod view;
mod workspace;

use gpui::{prelude::*, *};
use tokio::runtime::Builder;
use wirehub_core::DriverRegistry;
use wirehub_simulator::Simulator;
use workspace::Workspace;

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_timer(log_time::LocalLogTimer)
        .with_target(false)
        .init();
    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let handle = runtime.handle().clone();
    let mut registry = DriverRegistry::default();
    registry.register(Simulator)?;
    registry.register(wirehub_modbus::ModbusTcp)?;
    registry.register(wirehub_modbus::ModbusRtu::default())?;
    registry.register(wirehub_s7::SiemensS7)?;
    registry.register(wirehub_mc::MitsubishiMc)?;
    registry.register(wirehub_custom::CustomTcp)?;
    registry.register(wirehub_custom::CustomSerial)?;
    registry.register(wirehub_ads::BeckhoffAds::default())?;
    registry.register(wirehub_opcua::ua_client::OpcUaClient)?;
    let plugin_faults = wirehub_plugin::PluginStore::for_user()
        .map(|store| store.register(&mut registry))
        .unwrap_or_default();
    Application::new()
        .with_assets(gpui_component_assets::Assets)
        .run(move |cx| {
            gpui_component::init(cx);
            gpui_component::set_locale("zh-CN");
            menu::setup(cx);
            theme::apply(gpui_component::ThemeMode::Light, None, cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1240.), px(770.)),
                    cx,
                ))),
                window_min_size: Some(size(px(1040.), px(640.))),
                titlebar: Some(TitlebarOptions {
                    title: Some(
                        concat!("WireHub ", env!("CARGO_PKG_VERSION"), " · 工业通信工作台").into(),
                    ),
                    ..Default::default()
                }),
                ..Default::default()
            };
            cx.open_window(options, move |window, cx| {
                let workspace =
                    cx.new(|cx| Workspace::new(handle, registry, plugin_faults, window, cx));
                menu::route_commands(window.window_handle(), &workspace, cx);
                cx.new(|cx| gpui_component::Root::new(workspace, window, cx))
            })
            .expect("无法创建 WireHub 原生窗口");
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            cx.activate(true);
        });
    Ok(())
}
