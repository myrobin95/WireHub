# WireHub · Industrial connectivity workbench

<img src="app/assets/wirehub.png" alt="WireHub logo" width="80">

[中文](README.md) | English

WireHub is a Rust desktop application for Windows that brings PLC acquisition, live tag monitoring and data publishing into one process. It uses **Kepware KEPServerEX (KepServer) as a benchmark** for connecting devices and managing tags. Organize devices by channel, inspect values, timestamps and quality, and publish the same readings to OPC UA clients or an MQTT broker.

![WireHub monitoring four simulated tags with live values, quality indicators and an outlet temperature trend](docs/images/wirehub-workbench.png)

## Read your first tag without a PLC

On Windows x64, install stable Rust with the MSVC toolchain, Visual Studio C++ Build Tools and the Windows SDK. Run these commands in PowerShell:

```powershell
git clone https://github.com/myrobin95/WireHub.git
cd WireHub
cargo +stable run --locked
```

1. Click **打开** (Open) and select the [OPC UA simulator project](examples/opcua-demo.wirehub.json). Select **模拟设备 01** in the device tree. Its outlet temperature and valve feedback update every 500 ms.
2. Select **出口温度** (outlet temperature) to inspect its trend and timestamp. Stop and restart acquisition to see how quality changes.
3. Click **启动 OPC UA** to start the server. In an OPC UA client, connect anonymously to `opc.tcp://127.0.0.1:4840`, browse the project under Objects and subscribe to the temperature tag. This demo endpoint provides read-only access on loopback.

## Device connectivity

| Protocol | Implemented scope |
| --- | --- |
| Modbus TCP / RTU | Batched reads, writes and multiple RTU units on a shared serial bus |
| Beckhoff ADS | TwinCAT symbols, batch I/O and change notifications |
| Siemens S7 | Classic absolute addressing and read-only tag import from TIA Portal Openness XML |
| Mitsubishi MC / SLMP | Binary 3E over TCP, contiguous reads and write acknowledgement |
| OPC UA Client | Browse, import, subscribe and poll with certificate trust |
| Custom TCP / serial | Extract fields from fixed-length responses, or add a native driver through the C ABI |

The workbench supports CSV tag import, engineering-unit scaling, on-demand polling and per-device diagnostics. Its OPC UA server exposes the live cache for browsing, reads and subscriptions, with writes subject to permissions. Its MQTT publisher sends cached samples on a configured interval. [Example projects](examples/) · [Driver SDK](sdk/README.md) · [MQTT configuration (Chinese)](docs/mqtt-publishing.md)

## Scope and testing

WireHub is independently developed. The feature comparison tracks tag generation, scaling, demand polling, diagnostics and offline-device scheduling. Test coverage includes protocol loopbacks, virtual serial devices, an independent OPC UA client and a 4,096-tag simulator project. Physical controller interoperability, production brokers, clean Windows installation and 24-hour field stability still need validation. [KEPServerEX comparison (Chinese)](docs/kepserver-gap-review.md) · [Validation notes (Chinese)](docs/workbench-and-acceptance.md)

## Build and contribute

```powershell
cargo +stable test --workspace --locked
cargo +stable build --release --locked
```

The release build produces `target/release/wirehub.exe`. To report device compatibility, include the model, firmware, protocol, expected and observed values, and a sanitized tag list or simulator project. [Open an issue](https://github.com/myrobin95/WireHub/issues)

## About the author

I’m Robin955, an industrial software engineer working on supervisory applications, software architecture, industrial communications and edge computing. I enjoy building lightweight, reliable tools with Rust and .NET. I also maintain TailPouch, a remote access client for Windows. [GitHub profile](https://github.com/myrobin95) · [TailPouch](https://github.com/myrobin95/TailPouch)

I’m open to freelance projects involving supervisory software, device communications and edge computing.

Email: [850649506@qq.com](mailto:850649506@qq.com)

## License

The WireHub source is available for noncommercial use under **PolyForm Noncommercial 1.0.0**. Commercial use requires separate permission. [License](LICENSE)
