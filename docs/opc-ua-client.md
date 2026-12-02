# OPC UA Client 接入

OPC UA Client 是 WireHub 的南向驱动，连接已有的 OPC UA Server。采集结果进入同一实时缓存，可以在工作台查看，也可以由本项目的 OPC UA Server 发布给其他客户端。

## 在工作台接入

1. 在「采集 → 添加 OPC UA Client 设备」填写服务器的完整端点，例如 `opc.tcp://192.0.2.30:4840/UA/Server`。选择服务器支持的安全模式并测试连接。
2. 选择新增设备并启动采集，打开「Tag → 浏览设备地址」。可按服务器分支、名称或地址筛选。单击变量会预填名称、地址、类型和点组。开启「批量选择」，可用「全选筛选结果」导入一个分支的变量。新增点按分支命名点组，默认为只读。已有地址默认跳过。勾选「更新唯一匹配地址的名称和类型」后，可更新唯一匹配点并保留 ID、点组、访问权限及工程量换算。
3. 在实时表检查数据、质量和源时间。希望发布给其他客户端时，再为本项目单独配置并启动北向 OPC UA Server。

可用两个本机窗口验证。在第一个窗口打开 [Server 演示项目](../examples/opcua-demo.wirehub.json)，从「OPC UA」启动服务器。在第二个窗口打开 [Client 回环项目](../examples/opcua-client-loopback.wirehub.json)，查看远端温度及浏览阀门点。

可以手工填写节点地址，比如 `nsu=urn:example:plc;s=Counter`。浏览生成的地址优先使用命名空间 URI，连接重建时重新解析服务器分配的 NamespaceIndex。旧式 `ns=2;s=Counter` 也可输入，使用数字索引时需要自行核对服务器变更。

## 证书和权限

- 安全连接默认使用 `Basic256Sha256 / SignAndEncrypt`，也可选择 `Aes128Sha256RsaOaep` 或 `Aes256Sha256RsaPss`。端点按所选策略匹配，并校验证书主机名、应用 URI 和有效期。先用「OPC UA → Client：导入已核实的服务器证书」导入上游服务器的 DER 公共证书，再通过「Client：生成或打开证书目录」取得 `own/cert.der`，并在上游服务器的客户端信任列表中加入它。
- 客户端默认使用 `%LOCALAPPDATA%\WireHub\opcua-client\pki`。设备高级设置可指定绝对路径。菜单按当前选中的 OPC UA Client 设备选择 PKI，其他情况下使用默认位置。
- 服务器启用了账号认证时，配置用户名和一个环境变量名。进程启动时需能读取该环境变量中的口令。项目 JSON 只保存用户名和变量名。匿名用户和普通用户能执行哪些操作由上游服务器决定。
- 可切换成本机只读，用于数字回环地址上的测试服务器。远程端点要求签名加密。本机只读 Tag 禁止写入。通过安全端点写入时，只有服务器明确返回成功才显示确认。

## 浏览和采集范围

浏览从 Objects 开始，遍历最多 1024 个本地节点，列出可查询类型的 WireHub 支持的标量变量。数组、结构体、方法和远程引用不导入。大项目可按已知 NodeId 手工配置。

每台设备最多注册 64 个变化监控项，其余点位按各自配置周期轮询。服务端可以修订订阅间隔。已订阅点仍定期读回，首读、通知缺失和连接重建时能恢复质量。客户端回调保留每个点最新的待传值。连接中断后由采集引擎新建会话，重新解析命名空间并注册监控项。

可为数值监控项配置绝对死区，单位采用设备原始值。超过死区的变化和质量变化仍可触发通知。服务器拒绝的监控项继续轮询。定期校对读数与手动刷新使用正常的 Read 服务。设为 0 或留空使用服务器默认变化通知。[OPC UA DataChangeFilter](https://reference.opcfoundation.org/specs/OPC-10000-4/7.22.2)

隔离回环测试覆盖分支浏览、类型、读数、订阅、断线和服务器重启。加密用例使用临时证书，验证两种 AES 策略、未信任证书拒绝和授权写入。

[PTC OPC UA Client 接入手册](https://support.ptc.com/help/kepware/features/en/kepware/features/OPCUACONFIGMNGR/quick-start-tutorial.html) · [OPC 基金会 NodeId 字符串编码](https://reference.opcfoundation.org/specs/OPC-10000-6/5.1.12)
