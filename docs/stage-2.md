# 阶段二设备接入

本阶段增加 Modbus TCP 和 Beckhoff ADS 静态驱动。可以用工作台添加设备和点位，也可以通过项目文件配置。实时监控沿用同一 Tag 表格和属性面板。

## 配置示例

先复制适用模板，编辑本地副本，最后在 WireHub 选择「打开」。示例使用回环地址，地址、AMS Net ID 和点表均需按现场设备填写。示例点默认为只读。

- [Modbus TCP 示例项目](../examples/modbus-tcp.wirehub.json)
- [Beckhoff ADS 示例项目](../examples/beckhoff-ads.wirehub.json)

| 字段 | Modbus TCP | Beckhoff ADS |
| --- | --- | --- |
| `channel.driver` | `modbus-tcp` | `beckhoff-ads` |
| `device.address` | 数字 IP 和端口，例如 `192.0.2.10:502` | 路由器 IPv4 和 TCP 端口，例如 `192.0.2.20:48898` |
| `device.parameters` | `unit_id` 默认 1，`word_order` 默认 `high_first`，亦可用 `low_first` | `ams_net_id` 必填，`ads_port` 默认 851。可选 `source_ams_net_id`、`source_ads_port` 和 `notifications` |
| `tag.address` | `coil:0`、`discrete:0`、`holding:0`、`input:0`，均为零基偏移 | PLC 符号全名，例如 `MAIN.Counter` |
| 支持类型 | 位区为 Bool，寄存器为 16/32/64 位有符号及无符号整数、Float、Double | BOOL、INT、UINT、DINT、UDINT、LINT、ULINT、REAL、LREAL 及同 ADS 基础类型和长度的标量 |
| 可写区域 | Coil、Holding，要求点位 `access = "ReadWrite"` | 允许写入的标量符号，要求点位 `access = "ReadWrite"` |

默认使用读取轮询。南向请求采用毫秒超时及重连间隔。Modbus 先合并同区的连续地址，按功能码限制拆分读取，单地址被拒绝时尝试读取邻点。字节传输以寄存器为单位使用大端，多字寄存器顺序独立配置。现场设备手册给出从 1 开始的地址时，转换后再填入配置。[Modbus 官方应用协议](https://www.modbus.org/file/secure/modbusprotocolspecification.pdf)

ADS 要求 TwinCAT 路由允许请求中的本机 AMS Net ID。未显式配置本机标识时使用 `ads` 库从本机 IPv4 生成的默认 AMS 地址。应用通过网络路由与 Runtime 连接。TwinCAT 本机路由器的动态端口申请模式暂未接入，可以使用另一台设备或独立网卡上的网络地址做现场测试。ADS 会话上限为 16，请求超时配置上限为 10000 ms。会话获取符号类型、长度和句柄，再按每批最多 64 项执行 Sum Read，重连时重建句柄。可从工作台浏览 PLC 符号。[Beckhoff ADS 设备标识](https://infosys.beckhoff.com/content/1033/tc3_ads_intro/116159883.html) · [ADS API](https://docs.rs/ads/0.4.4/ads/client/struct.Device.html)

在 ADS 设备表单勾选「启用 ADS 原生变化通知」，或在设备参数中设置 `"notifications": true`。注册最多 64 个点，变化检查周期至少 20 ms，已订阅点以至少 2 秒的周期读回校对。其余点和不支持通知批处理的 Runtime 按原配置轮询。通知保留 PLC 的 FILETIME 源时间，旧项目默认为轮询。退出或重连时先注销通知，再释放符号句柄。[Beckhoff ADS Device Notification](https://infosys.beckhoff.com/content/1033/tc3_grundlagen/115883019.html)

## Modbus RTU

通过「采集 → 添加 Modbus RTU 设备」填写 Windows 串口名（例如 `COM3`）、从站地址（1–247）、波特率、校验位和停止位。默认 19200 bit/s、8 位数据、偶校验、1 位停止位。校验位可填 `even`、`odd` 或 `none`。串口应答超时留空时取 250 ms 与通道请求超时中的较小值。

同一串口上的设备使用相同的波特率、校验位和停止位，由一个总线连接轮流收发。发生链路超时后，驱动等待一个配置的应答窗口，再重开串口并清理接收缓冲区。测试连接检查串口能否打开。打开串口后，添加只读 Tag 并获取首个有效读数即可核对从站应答。

Tag 地址、数据类型、字序和读写权限沿用上表的 Modbus TCP 列，例如 `holding:0`（16 位保持寄存器）和 `coil:0`（Bool）。虚拟串口台架覆盖多从站并发请求路由、寄存器写回及无应答恢复。Windows COM 驱动与实际 RS-485 适配器仍需现场互通。[Modbus 串行线路规范](https://www.modbus.org/file/secure/modbusoverserial.pdf)

## 写入和诊断

选中设备后，使用「采集 → 立即刷新当前设备」读取该设备已配置的所有 Tag。设备需已启动并连接。刷新结果会记录正常、不确定和异常的点数。「采集 → 当前设备采集模式」可以切换为仅按需采集。此模式会保持连接和重连，省略启动读数、周期轮询及原生变化订阅。模式保存到项目，切换回周期采集时继续使用原有扫描周期。

在台架上使用可安全写入的测试 Tag，将点位属性设为 `ReadWrite`。选中质量为 Good 的点，点击「写入值」，输入目标值，选择「检查并写入」，核对设备名和地址后确认。Bool 接受 `true`、`false`、`1`、`0`。写入请求由所属设备任务串行执行，缓存值以之后的轮询为准。通信超时后日志显示执行结果未知，下一次读回用于判定现场值。写入队列每台设备上限为 32，过期或旧会话请求退回。

断开时，在线状态切换为重连等待，Tag 标为 Bad 并显示错误诊断。单点错误影响对应的点，其他有效点继续刷新。Modbus TCP 和 ADS 的轮询响应不带设备源时间，表格使用服务器接收时间。设备诊断行显示连接信息、会话失败次数与最近有效读数。「视图 → 通信诊断」支持按设备、地址和错误筛选，也可仅查看异常设备。

通信诊断按设备累计读批次结果、读点质量、订阅通知、实际下发的写入结果，以及最近、平均和最长的驱动调用耗时。重连后保留统计。可显式启用当前设备的驱动操作记录，点击「刷新」查看最新 128 条，并可复制记录或清零。记录含时间、操作类别、结果、点数和耗时，覆盖驱动调用边界。停止采集后清除本轮统计和记录。

Modbus TCP/RTU、Mitsubishi MC、自定义 TCP/IP 和自定义串口还支持「查看 TX/RX 报文」与独立的报文记录开关。内存最多保留最近 128 个完整帧的时间、方向、原长度和前 48 字节。只有在通信诊断中显式打开记录才积累报文。复制时使用当前视图的文本。

Modbus RTU 按所选从站记录发送帧和已通过校验的应答帧。短帧预览包含原始 CRC 字节，设备异常应答也可查看。超时时，已发送的 TX 留在该从站记录中，截断或未被当前请求接受的 RX 不进入记录。串口在恢复窗口后重开并清理接收缓冲区。对于恢复窗口结束后才到达的同站、同功能码应答，RTU 的帧结构没有事务 ID 可区分新旧请求。[Modbus 串行线路规范](https://www.modbus.org/file/secure/modbusoverserial.pdf)

在设备编辑器的「显示通道设置」填写「退避起始次数」和「最长重连间隔」后，每台设备各自统计连续会话故障。达到阈值后，每次失败将间隔翻倍，直到达到上限。收到有效的协议应答后，连续故障次数清零。两项留空时沿用固定重连间隔。

## 验收

自动检查使用本机回环端口。Modbus 台架覆盖连续读、低字序、多寄存器写入、只读保护、设备拒绝、超时结果未知和重连。ADS 台架覆盖状态读取、符号元数据与长度校验、Sum Read、写回、过期句柄重连与释放。

现场验收使用实际 Modbus TCP 设备和 TwinCAT 工程。对照设备点表及控制器原值，检查数据类型、字序、ACL、实际写入回执和恢复时间。保留硬件、固件、点表和运行记录。
