# KEPServerEX 功能对照

对照 PTC 官方帮助梳理 WireHub 的工业通信功能。保留原计划的 Rust 单进程工作台，并按现场接入、数据正确性和故障诊断的需求推进。

| 能力 | WireHub 当前实现 | 后续差距 |
| --- | --- | --- |
| [OPC UA Client](https://www.ptc.com/~/media/kepware-store/en/manuals/opc-ua-client-manual) | 支持双向证书信任、三项签名加密策略、按分支浏览和导入、数值订阅绝对死区及断线重建。 | 长时间会话互通验收。 |
| [自动生成 Tag](https://support.ptc.com/help/kepware/drivers/en/kepware/drivers/device-properties-tag-generation_65.html) | OPC UA 导入按分支生成点组，可选择更新唯一匹配地址。CSV 支持独立新增、跳过同名及更新唯一同名。Siemens S7 支持从 TIA Portal Openness XML 变量表生成只读 Tag。 | 其他 PLC 厂商点表格式和工程文件。 |
| [工程量换算](https://support.ptc.com/help/kepware/kepware_server/en/kepware/server/scaling.html) | 支持线性、平方根、可选数值发布类型和工程量写入反算。OPC UA 提供量程和单位属性。 | 现场量程互通验收。 |
| [按需采集](https://support.ptc.com/help/kepware/kepware_server/en/kepware/server/device-demand-poll.html) | 支持指定设备立即刷新及持久化的仅按需采集模式。 | 现场设备互通验收。 |
| [通信诊断](https://support.ptc.com/help/kepware/kepware_server/en/kepware/server/channel-diagnostics.html) | 支持读写和时延统计、可选驱动操作记录、支持协议的 TX/RX 报文预览和 OPC UA 只读统计 Tag。 | 更多驱动的报文级覆盖。 |
| [离线设备调度](https://support.ptc.com/help/kepware/kepware_server/en/kepware/server/communications-management.html) | 每设备独立会话和故障计数。通道可选择分级退避并配置失败阈值和最大间隔。 | 现场设备和跨设备长时间压力验收。 |

原计划列出的 Modbus RTU、Siemens S7、Mitsubishi MC、自定义 TCP/IP 与串口及 MQTT 已接入，本机自动回归覆盖这些驱动。现场设备、生产 Broker、干净系统安装和长时间运行需要各自的验收环境。
