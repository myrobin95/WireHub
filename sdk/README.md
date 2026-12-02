# WireHub 协议插件 SDK · ABI 1.0

本 SDK 面向受信任的第三方协议驱动。宿主在启动时从当前用户插件目录加载库。使用 C 函数表，可由 C、C++ 或 Rust 构建。插件生命周期已在 Windows x64 和 openEuler Linux x64 上验证。桌面发行包当前面向 Windows。

## 构建和安装示例

1. 在 Visual Studio x64 开发 PowerShell 运行 `./sdk/build-sample.ps1`。
2. 生成的 `plugin.json` 和 `counter.dll` 位于 `target/plugin-sdk/counter`。在 WireHub 选择「插件 → 安装 / 更新插件」，选择清单，确认来源后重启。
3. 打开 [示例项目](../examples/sdk-counter.wirehub.json)。首读为 41，可在属性面板写入新的 Int32，并在下一次轮询时读回。
4. 同一 ID 的有效包可更新。重启前的已加载版本仍服务当前会话。「协议驱动与插件」可启用或禁用已安装插件。

在 Linux x64 上运行 `sh sdk/build-sample.sh` 可生成 `target/plugin-sdk/linux-x64` 下的 `counter.so` 和清单。默认插件目录为 `~/.local/share/WireHub/plugins`，可通过绝对路径 `XDG_DATA_HOME` 指定数据根目录。

## 接口

实现 [wirehub_driver_v1](wirehub_driver.h)，返回有效期覆盖整个动态库生命周期的函数表。填入函数表字节数与版本。宿主核对清单、架构、SHA-256 和 ABI 版本，再注册驱动。有问题的插件记录加载错误。ABI 1.0 支持轮询。插件持有自己的设备句柄，宿主不会释放插件分配的内存。

| 操作 | UTF-8 JSON 输入 | 成功输出 |
| --- | --- | --- |
| VALIDATE | `[channel, device]` | `null` |
| CONNECT | 与 VALIDATE 相同 | `null` |
| BROWSE | `null` | 符号或地址的字符串数组 |
| READ_BATCH | 按请求顺序排列的 Tag 配置数组 | 同长度、同顺序的结果数组 |
| WRITE | `[tag, value]` | 收到设备确认后返回 `null` |
| DISCONNECT | `null` | `null` |

Channel 内的设备集合在调用时为空，所选 Device 单独传入。Channel、Device、Tag 对象沿用项目 JSON 同名字段。Value 采用外部标记形式，例如 `{"Int32":41}`、`{"Bool":true}`。成功读取的单点为 `{"Ok":{"value":{"Int32":41},"quality":"Good","source_timestamp":null}}`。单点失败为 `{"Err":"符号不存在"}`。设备源时间可用对象 `{"secs_since_epoch":1760000000,"nanos_since_epoch":0}` 给出。

0 表示成功。2 表示设备已明确拒绝写入。传输失败或确认结果未知应返回 3，宿主不会自动重发写请求。失败时可返回 UTF-8 诊断文本。宿主提供输入、输出缓冲区和输出字节数指针，单次输入和输出限制为 256 KiB。插件必须在回调返回前复制任何要保留的数据。

同一会话的回调由同一后台工作线程串行调用，插件应支持不同设备会话并行运行。资源在 DISCONNECT 或 destroy 释放。I/O 必须有自身超时和清理能力。异常应转换为返回码，异常或 panic 不得跨越 C 边界。进程内插件共享宿主权限，ABI 与哈希只检查兼容性和内容完整性。

## 清单

字段包括 `id`、`name`、`version`、`target`、`abi_major`、`abi_minor`、`library`、`sha256` 和可选的 `writable`。清单和动态库放在同一目录。安装时先校验，再以内容摘要保存动态库并替换该插件的清单。ID 应稳定，支持小写字母、数字、连字符。Windows x64 使用 `x86_64-windows`，Linux x64 使用 `x86_64-linux`。ABI 1.0 对应 `abi_major: 1`、`abi_minor: 0`。

宿主集成测试使用独立编译的动态库走完安装、发现、加载、读取、写入、更新、拒绝不兼容 ABI 和禁用。将生成清单的绝对路径赋给 `WIREHUB_TEST_PLUGIN_MANIFEST`，运行 `cargo test -p wirehub-plugin --locked -- --ignored`。
