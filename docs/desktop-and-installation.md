# 设备配置与 Windows 安装

## 管理项目

- 「文件 → 打开」恢复现有工程并按工程设置采集。「导出项目」保存 JSON 副本。「导入为独立项目」读取并预览配置，确认后建立新的 OPC UA 命名空间，可用「保存」选择位置。切换项目和退出时可先保存未保存的更改。
- 「采集」可添加模拟设备、Modbus TCP/RTU、Beckhoff ADS、Siemens S7、Mitsubishi MC、OPC UA Client 与自定义设备。支持复制和移除设备，以及调整通道超时和退避。编辑保留设备 ID 和 Tag，重建受影响的会话。[设备接入指南](stage-2.md) · [S7、MC 与自定义设备](native-protocols.md)
- 「Tag」支持添加、编辑、移除和浏览地址。「从点表文件导入」接受 CSV，选中 Siemens S7 设备时可导入 TIA Portal Openness XML。编辑保留原有 Tag ID。ADS 浏览 PLC 符号。Modbus 以设备点表为准，界面可选择已配置的地址。实时表按 Tag 名称或地址筛选。
- 「视图」可查看项目概览、按关键字筛选通信诊断、收起运行日志和复制诊断记录。运行日志与通信诊断按本地时间显示，复制的时间带日期和时区偏移。连接状态、采集批次和北向接口状态显示在底部状态栏。
- 「插件」显示已加载驱动、磁盘安装记录和加载失败原因。安装、更新和开关插件在重启后生效。[插件 SDK](../sdk/README.md)

在「视图 → 通信诊断」按需刷新和筛选，再点击「导出报告」保存 UTF-8 文本。报告包含项目名称、带本地时区的导出时间和筛选后的设备状态与统计。窗口正在显示的当前设备记录会附在报告末尾，跟随窗口选择的「驱动操作」或「TX/RX 报文」视图。

### 右键快捷操作

- 在项目资源管理器中右键设备，可刷新、打开通信诊断、切换采集模式、添加或导入 Tag，以及复制设备地址。支持图形配置的设备可从这里编辑和复制配置。右键通道或栏标题可添加设备。
- 在实时表格中右键 Tag 行，可编辑、复制地址或当前值、移除，以及对允许写入的点发起写入。写入和移除沿用确认流程。右键「实时 Tag」标题或空表可添加、浏览和导入点位。

## CSV 点表

字段为 `device_id,group,tag_name,address,data_type,access`，可选 `tag_id,scan_ms,unit,description`。文件使用 UTF-8。预览显示新增、更新、跳过和受影响设备数，确认后应用。

- 「新增独立 Tag」沿用旧行为。空 `tag_id` 会创建独立点，可保留同一地址的多个别名。
- 「跳过同名」按设备 ID、完整点组路径、Tag 名称匹配，已有同名点时跳过。
- 「更新唯一同名」更新唯一匹配点，无匹配时新增，多个匹配时在预览报错。比较区分大小写。

填写已有 `tag_id` 时，各模式均优先按 ID 更新，保留 ID 与工程量换算。同一 Tag 在同批中只更新一次。[CSV 示例](../examples/modbus-tags.csv)

## Windows x64 安装包

安装包由 WiX Toolset 6 构建，是可离线运行的 per-user MSI。安装应用文件和开始菜单快捷方式，工程、证书和插件继续由用户目录管理。卸载移除程序和快捷方式，用户文件留在原处。

本地构建需要 Rust Stable、MSVC、Windows SDK、WiX 6 与 Visual Studio x64 Redist 文件。构建示例使用 PowerShell。

```powershell
dotnet tool install wix --version 6.0.2 --tool-path target/tools/wix
./packaging/build-msi.ps1 -Wix ./target/tools/wix/wix.exe -RuntimeDll '<VS Redist x64>/vcruntime140.dll'
```

安装包输出到 `target/installer`，命名使用 Cargo 中的应用版本。Windows 上可使用 WiX ICE 和 MSI 管理解包验证文件。向用户分发前需完成签名、干净系统安装、升级和卸载验收，以及依赖许可证核对。[WiX Package 文档](https://docs.firegiant.com/wix/schema/wxs/package/) · [Microsoft Visual C++ Redist](https://learn.microsoft.com/en-us/cpp/windows/redistributing-visual-cpp-files)
