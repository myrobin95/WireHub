use gpui::{Action, AnyWindowHandle, App, Entity, KeyBinding, Menu, MenuItem, actions};
use gpui_component::WindowExt;

use crate::workspace::{Command, Workspace};

actions!(
    wirehub,
    [
        NewProject,
        OpenProject,
        SaveProject,
        SaveProjectAs,
        CloseWindow,
        AddSimulator,
        ToggleAcquisition,
        RefreshDevice,
        DeviceScanMode,
        ToggleLog,
        ToggleTheme,
        ConfigureUa,
        ToggleUa,
        ConfigureMqtt,
        ToggleMqtt,
        OpenUaCertificates,
        TrustUaCertificate,
        OpenUaClientCertificates,
        TrustUaServerCertificate,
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
        Drivers,
        InstallPlugin,
        Export,
        ImportProject,
        Overview,
        Diagnostics,
        CopyDiagnostics,
        ImportTags,
    ]
);

pub fn setup(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-n", NewProject, None),
        KeyBinding::new("ctrl-o", OpenProject, None),
        KeyBinding::new("ctrl-s", SaveProject, None),
        KeyBinding::new("ctrl-shift-s", SaveProjectAs, None),
        KeyBinding::new("f5", ToggleAcquisition, None),
    ]);
    cx.set_menus(vec![
        Menu {
            name: "文件".into(),
            items: vec![
                MenuItem::action("新建项目…", NewProject),
                MenuItem::action("打开项目…", OpenProject),
                MenuItem::separator(),
                MenuItem::action("保存", SaveProject),
                MenuItem::action("另存为…", SaveProjectAs),
                MenuItem::action("导出项目…", Export),
                MenuItem::action("导入为独立项目…", ImportProject),
                MenuItem::separator(),
                MenuItem::action("退出", CloseWindow),
            ],
        },
        Menu {
            name: "采集".into(),
            items: vec![
                MenuItem::action("启动 / 停止采集", ToggleAcquisition),
                MenuItem::action("立即刷新当前设备", RefreshDevice),
                MenuItem::action("当前设备采集模式…", DeviceScanMode),
                MenuItem::separator(),
                MenuItem::action("添加模拟设备", AddSimulator),
                MenuItem::action("添加 Modbus TCP 设备…", AddModbus),
                MenuItem::action("添加 Modbus RTU 设备…", AddModbusRtu),
                MenuItem::action("添加 Siemens S7 设备…", AddSiemensS7),
                MenuItem::action("添加 Mitsubishi MC 设备…", AddMitsubishiMc),
                MenuItem::action("添加自定义 TCP/IP 设备…", AddCustomTcp),
                MenuItem::action("添加自定义串口设备…", AddCustomSerial),
                MenuItem::action("添加 Beckhoff ADS 设备…", AddAds),
                MenuItem::action("添加 OPC UA Client 设备…", AddOpcUaClient),
                MenuItem::action("编辑当前设备…", EditDevice),
                MenuItem::action("复制当前设备配置…", CopyDevice),
                MenuItem::action("移除当前设备…", RemoveDevice),
            ],
        },
        Menu {
            name: "Tag".into(),
            items: vec![
                MenuItem::action("添加 Tag…", AddTag),
                MenuItem::action("编辑所选 Tag…", EditTag),
                MenuItem::action("移除所选 Tag…", RemoveTag),
                MenuItem::separator(),
                MenuItem::action("浏览设备地址…", BrowseTags),
                MenuItem::action("从点表文件导入…", ImportTags),
            ],
        },
        Menu {
            name: "OPC UA".into(),
            items: vec![
                MenuItem::action("端点设置…", ConfigureUa),
                MenuItem::action("启动 / 停止服务器", ToggleUa),
                MenuItem::separator(),
                MenuItem::action("导入受信任客户端证书…", TrustUaCertificate),
                MenuItem::action("打开证书目录", OpenUaCertificates),
                MenuItem::separator(),
                MenuItem::action("Client：导入已核实的服务器证书…", TrustUaServerCertificate),
                MenuItem::action("Client：生成或打开证书目录", OpenUaClientCertificates),
            ],
        },
        Menu {
            name: "MQTT".into(),
            items: vec![
                MenuItem::action("发布设置…", ConfigureMqtt),
                MenuItem::action("启动 / 停止发布", ToggleMqtt),
            ],
        },
        Menu {
            name: "插件".into(),
            items: vec![
                MenuItem::action("协议驱动与插件…", Drivers),
                MenuItem::action("安装 / 更新插件…", InstallPlugin),
            ],
        },
        Menu {
            name: "视图".into(),
            items: vec![
                MenuItem::action("项目概览…", Overview),
                MenuItem::action("通信诊断…", Diagnostics),
                MenuItem::separator(),
                MenuItem::action("显示 / 隐藏运行日志", ToggleLog),
                MenuItem::action("复制诊断日志", CopyDiagnostics),
                MenuItem::action("切换深色 / 浅色", ToggleTheme),
            ],
        },
    ]);
}

pub fn route_commands(window: AnyWindowHandle, workspace: &Entity<Workspace>, cx: &mut App) {
    bind::<NewProject>(window, workspace, Command::New, cx);
    bind::<OpenProject>(window, workspace, Command::Open, cx);
    bind::<SaveProject>(window, workspace, Command::Save, cx);
    bind::<SaveProjectAs>(window, workspace, Command::SaveAs, cx);
    bind::<CloseWindow>(window, workspace, Command::Close, cx);
    bind::<AddSimulator>(window, workspace, Command::Add, cx);
    bind::<ToggleAcquisition>(window, workspace, Command::Toggle, cx);
    bind::<RefreshDevice>(window, workspace, Command::RefreshDevice, cx);
    bind::<DeviceScanMode>(window, workspace, Command::DeviceScanMode, cx);
    bind::<ToggleLog>(window, workspace, Command::ToggleLog, cx);
    bind::<ToggleTheme>(window, workspace, Command::Theme, cx);
    bind::<ConfigureUa>(window, workspace, Command::ConfigureUa, cx);
    bind::<ToggleUa>(window, workspace, Command::ToggleUa, cx);
    bind::<ConfigureMqtt>(window, workspace, Command::ConfigureMqtt, cx);
    bind::<ToggleMqtt>(window, workspace, Command::ToggleMqtt, cx);
    bind::<OpenUaCertificates>(window, workspace, Command::OpenUaCertificates, cx);
    bind::<TrustUaCertificate>(window, workspace, Command::TrustUaCertificate, cx);
    bind::<OpenUaClientCertificates>(window, workspace, Command::OpenUaClientCertificates, cx);
    bind::<TrustUaServerCertificate>(window, workspace, Command::TrustUaServerCertificate, cx);
    bind::<AddModbus>(window, workspace, Command::AddModbus, cx);
    bind::<AddModbusRtu>(window, workspace, Command::AddModbusRtu, cx);
    bind::<AddSiemensS7>(window, workspace, Command::AddSiemensS7, cx);
    bind::<AddMitsubishiMc>(window, workspace, Command::AddMitsubishiMc, cx);
    bind::<AddCustomTcp>(window, workspace, Command::AddCustomTcp, cx);
    bind::<AddCustomSerial>(window, workspace, Command::AddCustomSerial, cx);
    bind::<AddAds>(window, workspace, Command::AddAds, cx);
    bind::<AddOpcUaClient>(window, workspace, Command::AddOpcUaClient, cx);
    bind::<EditDevice>(window, workspace, Command::EditDevice, cx);
    bind::<CopyDevice>(window, workspace, Command::CopyDevice, cx);
    bind::<RemoveDevice>(window, workspace, Command::RemoveDevice, cx);
    bind::<AddTag>(window, workspace, Command::AddTag, cx);
    bind::<EditTag>(window, workspace, Command::EditTag, cx);
    bind::<RemoveTag>(window, workspace, Command::RemoveTag, cx);
    bind::<BrowseTags>(window, workspace, Command::BrowseTags, cx);
    bind::<Drivers>(window, workspace, Command::Drivers, cx);
    bind::<InstallPlugin>(window, workspace, Command::InstallPlugin, cx);
    bind::<Export>(window, workspace, Command::Export, cx);
    bind::<ImportProject>(window, workspace, Command::ImportProject, cx);
    bind::<Overview>(window, workspace, Command::Overview, cx);
    bind::<Diagnostics>(window, workspace, Command::Diagnostics, cx);
    bind::<CopyDiagnostics>(window, workspace, Command::CopyDiagnostics, cx);
    bind::<ImportTags>(window, workspace, Command::ImportTags, cx);
}

fn bind<A: Action>(
    window: AnyWindowHandle,
    workspace: &Entity<Workspace>,
    command: Command,
    cx: &mut App,
) {
    let workspace = workspace.downgrade();
    cx.on_action(move |_: &A, cx| {
        let workspace = workspace.clone();
        // The menu may restore focus to a row that has already been rebuilt. Route commands
        // to the workspace directly and open dialogs after the menu has finished dismissing.
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                if !window.has_active_dialog(cx) {
                    let _ = workspace.update(cx, |view, cx| view.command(command, window, cx));
                }
            });
        });
    });
}
