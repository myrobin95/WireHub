# WireHub OPC UA Server

服务运行在 WireHub 进程内。启动采集和启动 OPC UA Server 是两个独立操作。客户端可浏览 Project / Channel / Device / TagGroup / Tag，读取当前值与质量，并订阅数据变化。

## 本机验证

1. 打开 [OPC UA 模拟项目](../examples/opcua-demo.wirehub.json)。
2. 在顶部工具栏点击「启动 OPC UA」，也可使用「OPC UA → 启动 / 停止服务器」。首次运行未配置端点时，先保存端点设置，再点启动。启动成功后按钮变为「停止 OPC UA」，状态栏显示「OPC UA 在线」，日志记录 `opc.tcp://127.0.0.1:4840`。
3. 用 OPC UA 客户端选择无安全策略和匿名身份。浏览 Objects 下的项目，读取出口温度及阀位，创建监控项。
4. 点击「停止采集」。服务端仍在线，有末值的 Tag 变为 Uncertain。恢复采集后等待首读，质量随后更新。

本机只读端点只允许回环 IP。该模式拒绝写入。修改项目结构后，服务自动关闭，重新启动端点以发布新地址空间。

连接 WireHub Server 时填写 `opc.tcp://IP:端口`。已保存的旧客户端连接如果包含 `/wirehub`，请删除该后缀。

工具栏的「端点设置」在 OPC UA Server 停止后可用。点击「停止 OPC UA」可以关闭服务，设备采集继续运行。

## 安全端点

在「OPC UA → 端点设置」选择本机明确的监听 IP 和端口，勾选「签名并加密」。Endpoint 安全策略为 Basic256Sha256。应用读取当前进程环境中的 `WIREHUB_OPCUA_READER_PASSWORD` 和 `WIREHUB_OPCUA_OPERATOR_PASSWORD`，至少配置一个。账号分别为 `reader` 和 `operator`。独立项目生成独立命名空间，保存与另存为保留此身份。项目与 CSV 文件均不包含口令、私钥或信任列表。

首次启动安全端点会生成本机应用实例证书。可从菜单打开证书目录，在客户端信任 `own/cert.der`。在 WireHub 选择「导入受信任客户端证书」，导入已通过其他途径核实的客户端 DER 公共证书。服务按显式信任验证客户端，启用证书时间检查。证书目录位于 `%LOCALAPPDATA%/WireHub/pki/<命名空间 ID>`。替换现场证书时，在停止服务后替换自己的证书与对应密钥，再启动服务。

读者可读取和订阅。操作员可对配置为 ReadWrite 的 Tag 写入。写入与原生界面共用设备队列，成功表示驱动得到设备确认。实时值之后由采集刷新。超时、通信异常、权限不足和设备拒绝返回 OPC UA 状态码。

一次 Write 服务调用最多包含 32 项。每台设备按请求顺序执行自己的点位，服务端按原顺序返回逐项状态。如果某点的写入应答超时，该点返回通信错误，同一设备批次中尚未发出的点返回失败。已经确认的点保留成功状态。

## 客户端映射

- 以配置中的 Namespace URI 确定 NamespaceIndex，再使用字符串 NodeId `tag/<Tag ID>`。移动点组或重命名时保持 Tag ID。
- 数据类型映射为对应 OPC UA 内置类型，ByteArray 使用 ByteString。设备没有源时间时只返回服务端时间。
- 会话上限 16。每会话 8 个订阅，每订阅最多 2048 个监控项，监控项队列最多 16。采样和发布间隔下限为 100 ms。
- 无首个有效样本时报告等待数据。点位类型异常、通信中断与采集停止按对应质量及状态码处理。[OPC UA DataValue](https://reference.opcfoundation.org/specs/OPC-10000-4/7.11) · [MonitoredItem](https://reference.opcfoundation.org/specs/OPC-10000-4/5.13)

在端点设置启用「发布设备只读通信统计」后，设备下出现 `_Statistics` 文件夹。它包含 `UInt64` 形式的读写结果、超时、读点质量和订阅通知计数。节点 ID 为 `statistics/<百分号转义设备ID>/<计数名>`，例如 `statistics/sim-001/ReadCompleted`。停止采集后返回末次计数并标记为不确定。通信统计和 TX/RX 报文预览分别管理。[PTC 统计 Tag 说明](https://support.ptc.com/help/kepware/kepware_server/en/kepware/server/statistics-tags.html)

`cargo test -p wirehub-opcua --locked` 验证浏览、读取、订阅、签名加密、证书信任和角色权限。另有独立 Python asyncua 客户端的网络互通用例，设置 `WIREHUB_TEST_EXTERNAL_OPCUA` 指向安装 asyncua 的 Python，再运行 `cargo test -p wirehub-opcua --locked independent_python_client -- --ignored --nocapture`。[asyncua 项目](https://github.com/FreeOpcUa/opcua-asyncio)
