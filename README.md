# WireHub · 对标 KEPServerEX 的工业通信工作台

<img src="app/assets/wirehub.png" alt="WireHub 标志" width="80">

中文 | [English](README.en.md)

WireHub 用 Rust 将 PLC 采集、实时点表和数据发布放进一个 Windows 桌面程序。它**对标 Kepware KEPServerEX（KepServer）** 的设备接入与 Tag 管理工作流。你可以把不同协议的设备组织在同一份工程中，查看每个点的值、质量和时间戳，再通过 OPC UA 或 MQTT 把数据交给上位系统。

![WireHub 通过本地模拟通道采集四个 Tag，实时表显示点值与质量，下方展示出口温度趋势](docs/images/wirehub-workbench.png)

## 快速开始：在本机读取第一个点

准备 Windows x64、稳定版 Rust（MSVC 工具链）、Visual Studio C++ 构建工具和 Windows SDK。使用 PowerShell 运行：

```powershell
git clone https://github.com/myrobin95/WireHub.git
cd WireHub
cargo +stable run --locked
```

1. 点击「打开」，选择仓库中的 [OPC UA 模拟工程](examples/opcua-demo.wirehub.json)。在设备树选中「模拟设备 01」，可以看到出口温度和阀门反馈每 500 毫秒更新。
2. 选中「出口温度」查看趋势、单位和采样时间。点击「停止采集」观察末值与质量，再点「启动采集」恢复更新。
3. 要从另一个程序读取同一个点，点击「启动 OPC UA」，在 OPC UA 客户端以匿名身份连接 `opc.tcp://127.0.0.1:4840`，浏览 Objects 下的工程并订阅出口温度。该示例端点仅限本机只读访问。[OPC UA 操作指南](docs/opc-ua.md)

## 能接哪些设备

| 设备或协议 | 当前支持范围 |
| --- | --- |
| Modbus TCP / RTU | 按功能码与连续地址合并读取，支持设备写入和串口多从站。[接入指南](docs/stage-2.md) |
| Beckhoff ADS | TwinCAT 符号、批量读写和变化通知。[接入指南](docs/stage-2.md) |
| Siemens S7 | 经典绝对地址，可从 TIA Portal Openness XML 变量表生成只读 Tag。[地址与导入示例](docs/native-protocols.md) |
| Mitsubishi MC / SLMP | 二进制 3E TCP，支持相邻点位批读及写入确认。[地址格式](docs/native-protocols.md) |
| OPC UA Client | 浏览并导入上游节点，支持订阅、轮询和证书信任。[客户端配置](docs/opc-ua-client.md) |
| 自定义 TCP / 串口设备 | 从固定长度应答中按偏移读取字段。其他设备可通过 C ABI 扩展驱动。[协议说明](docs/native-protocols.md) · [插件 SDK](sdk/README.md) |

## 从点表到上位系统

- **点表与换算**。按通道、设备和点组组织 Tag，支持 CSV 导入和工程量换算。例如，可以把寄存器原始值换算成压力，让工作台和订阅方读取相同的工程值。[换算规则](docs/tag-scaling.md)
- **通信诊断**。设备掉线后可查看点质量、超时和重连计数。Modbus、MC 和自定义设备支持按需记录收发报文，用于核对设备实际应答。[诊断操作](docs/stage-2.md)
- **数据发布**。OPC UA Server 提供节点浏览、读写和变化订阅。MQTT 按配置周期将缓存中的点值与质量发给 Broker，支持 TLS。[OPC UA Server](docs/opc-ua.md) · [MQTT 发布](docs/mqtt-publishing.md)

## 对标范围与验证进度

WireHub 是独立开发的项目。与 KEPServerEX 的逐项对照涵盖自动生成 Tag、工程量换算、按需采集、通信诊断和离线设备调度。选型时可按所需功能查看已实现范围与待验证项。[KEPServerEX 功能对照表](docs/kepserver-gap-review.md)

已有测试覆盖协议回环、虚拟串口、独立 OPC UA 客户端和 4,096 点模拟采集。真实 PLC 与 RS-485 适配器互通、生产 MQTT Broker、干净 Windows 安装升级及现场 24 小时稳定性仍待验收。[测试条件与记录](docs/workbench-and-acceptance.md)

## 构建与参与

```powershell
cargo +stable test --workspace --locked
cargo +stable build --release --locked
```

优化构建生成 `target/release/wirehub.exe`。开发新驱动可从数据模型、会话接口和计数器插件示例入手。[架构设计](docs/architecture.md) · [插件示例](sdk/README.md) · [MSI 打包](docs/desktop-and-installation.md)

欢迎通过 Issue 提交设备兼容性报告。请注明设备型号、固件版本、协议、预期读数和实际结果，附上可复现问题的脱敏点表或模拟工程。[提交 Issue](https://github.com/myrobin95/WireHub/issues)

## 关于作者

我是 Robin955，一名工业软件工程师，主要做工业上位机、软件架构、工业通信与边缘计算。我喜欢用 Rust 和 .NET 开发轻量、可靠的软件。除了 WireHub，我也维护用于 Windows 远程访问的 TailPouch。[GitHub 主页](https://github.com/myrobin95) · [TailPouch](https://github.com/myrobin95/TailPouch)

我也承接工业上位机、设备通信和边缘计算方向的开发项目，欢迎交流合作。

联系邮箱：[850649506@qq.com](mailto:850649506@qq.com)

## 许可证

WireHub 源码以 **PolyForm Noncommercial 1.0.0** 公开，可按条款免费用于非商业目的。商业用途需另行取得授权。[许可证全文](LICENSE)
