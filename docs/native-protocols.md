# Siemens S7、Mitsubishi MC 与自定义设备

在「采集」选择对应设备类型，填写目标端点及通信参数，然后测试连接。连接建立后，在「Tag → 添加 Tag」填写下面的地址，并按照设备手册选择类型。网络设备地址使用数字 IP 和端口，例如 `192.0.2.10:102`。建议从只读测试点核对地址和现场值。

## Siemens S7

驱动键为 `siemens-s7`。使用经典 S7 over ISO-on-TCP。TCP 端口常用 102。设备参数为 `rack`（默认 0，范围 0–7）和 `slot`（默认 1，范围 0–31）。可访问的区域由 CPU 和 PLC 项目配置决定。

| 示例 | 类型 |
| --- | --- |
| `DB1.DBX0.0`、`I0.0`、`Q0.0`、`M0.0` | Bool |
| `DB1.DBW2`、`IW2`、`QW2`、`MW2` | Int16、UInt16 |
| `DB1.DBD4`、`ID4`、`QD4`、`MD4` | Int32、UInt32、Float |

地址可带前缀 `%`，不区分字母大小写。输入区 `I` 只读。对于依赖经典 PUT/GET 的 CPU，使用工程已经允许的通信权限和可绝对寻址的数据块。优化数据块、符号名以及 S7CommPlus 属于不同的访问方式。[Siemens 绝对地址说明](https://docs.tia.siemens.cloud/r/en-us/v20/functional-description-of-s7-300/400-cpus-s7-300-s7-400/addressing-s7-300-s7-400/summary-of-bit-byte-word-and-double-word-identifiers-s7-300-s7-400)

### 导入 TIA Portal 变量表

在 Openness 中将 PLC 变量表导出为 UTF-8 XML。回到 WireHub，选中目标 Siemens S7 设备，在「Tag → 从点表文件导入」中选择该 XML。预览显示新增和跳过数量，点击「导入」后再保存项目。[Siemens Openness 导出说明](https://docs.tia.siemens.cloud/r/en-us/v21/tia-portal-openness-api-for-automation-of-engineering-workflows/export/import/importing/exporting-data-of-a-plc-device/tag-tables/exporting-plc-tag-tables) · [示例 XML](../examples/siemens-tia-tags.xml)

PLC 变量表名用作点组。导入保留 Tag 名称、绝对地址及注释，注释优先使用简体中文。新点均为只读。默认跳过同点组的同名 Tag，也可选择「新增独立 Tag」。支持 `Bool`、`Int`、`UInt`、`Word`、`DInt`、`UDInt`、`DWord` 和 `Real`。常量会忽略。遇到不支持的变量类型或无效地址时，整批保留在预览阶段并显示错误。

## Mitsubishi MELSEC MC / SLMP

驱动键为 `mitsubishi-mc`。使用设备上配置的 **二进制 3E TCP** 端口，访问同站 CPU。直接路由参数是网络 `00`、站号 `FF`、模块 I/O `03FF`、多点站号 `00`。

| 区域 | 示例 | 类型 |
| --- | --- | --- |
| 十进制 D、十六进制 W | `D100`、`W1A` | 16/32/64 位整数、Float、Double |
| 十进制 M、十六进制 B、X、Y | `M0`、`B1A`、`X1A`、`Y1A` | Bool，输入区 X 只读 |

寄存器按低字节、低字在前解释。设备系列对地址区和实际容量有各自限制。驱动会合并相邻点位读取，并区分明确拒绝和应答中断后的未知写入结果。[三菱 SLMP 参考手册](https://dl.mitsubishielectric.com/dl/fa/document/manual/plc/sh080956eng/sh080956engl.pdf)

## 自定义 TCP/IP 与串口

驱动键分别为 `custom-tcp` 和 `custom-serial`。适用于发送固定查询、收到一条固定长度二进制应答的只读设备。输入经设备手册核对的查询字节，例如 `01 10 A0`。配置响应长度和数值字节序。每次读取从同一条响应解码该批点位。

| 参数或地址 | 填写方式 |
| --- | --- |
| `request_hex` | 1–4096 字节，使用连续十六进制或字节间空白 |
| `response_bytes` | 固定响应长度，1–65536 字节 |
| `byte_order` | `little`（默认）或 `big` |
| `byte:0` | 从第 0 字节解码配置的定长数值。Bool 字节值需为 0 或 1 |
| `bit:3.1` | Bool，取第 3 字节的位 1，最低位为 0 |

TCP 填数字 IP 和端口。Windows 串口填写 `COM3` 等端口名，配置波特率、校验位和停止位。串口设备独占其端口。数据位固定 8，默认 19200 bit/s、偶校验、1 位停止位。串口故障后等待一个通道请求超时，再打开端口并清理缓冲区。

此驱动按长度划分报文，适用的设备应答应无回显、主动上报、变长数据或须校验的协议状态。自定义握手、校验、可变帧和设备写入可通过 [第三方协议插件 SDK](../sdk/README.md) 接入。
