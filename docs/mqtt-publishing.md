# MQTT 发布

1. 先启动 WireHub 设备采集。
2. 打开「MQTT → 发布设置」，填写 Broker 主机、端口、客户端 ID、主题前缀和发布间隔，勾选「允许发布」后保存项目。
3. 单独执行「MQTT → 启动 / 停止发布」。固定状态栏显示连接情况。换项目、修改点表或停止采集会停止发布。

网络连接默认使用 TLS，服务端证书通过系统信任根和主机名验证。需要账号时，项目保存用户名和口令环境变量名。在启动 WireHub 之前为其进程配置变量值。隔离台架可取消 TLS，并使用匿名本机回环 Broker。

## 消息格式

协议版本为 MQTT 3.1.1。主题为 `<前缀>/<设备ID>/<Tag ID>`，默认前缀 `wirehub/v1`。设备和 Tag ID 中的非保留字节使用百分号转义。重新连接后按照当前缓存发布。发布采用 QoS 0，保留标记关闭。

消息为 UTF-8 JSON，包含 `schema_version`、`device_id`、`tag_id`、`data_type`、`value`、`quality`、`status`、`source_timestamp_unix_ms` 和 `server_timestamp_unix_ms`。64 位整数用十进制字符串保留精度，ByteArray 使用 JSON 数组。点位已设置工程量换算时，发布工程值和工程类型。尚无缓存样本的点在收到首次采样后开始发布。

发布器在客户端使用固定容量队列，连接中断时丢弃待发请求，按 1 至 30 秒逐步退避，重连后读取最新缓存。MQTT 台架覆盖本机 CONNECT、PUBLISH、断线恢复及 TLS 失败路径。[MQTT 3.1.1 标准](https://docs.oasis-open.org/mqtt/mqtt/v3.1.1/mqtt-v3.1.1.html)
