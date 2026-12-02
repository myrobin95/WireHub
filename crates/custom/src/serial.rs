use crate::SERIAL_KEY;
use anyhow::{Context, Result, ensure};
use std::collections::BTreeSet;
use tokio_serial::{
    ClearBuffer, DataBits, FlowControl, Parity, SerialPort, SerialStream, StopBits,
};
use wirehub_core::{Device, Project};

pub(super) struct SerialSettings {
    pub(super) port: String,
    baud_rate: u32,
    parity: Parity,
    stop_bits: StopBits,
}

impl SerialSettings {
    pub(super) fn parse(device: &Device) -> Result<Self> {
        let baud_rate = device
            .parameters
            .get("baud_rate")
            .map_or(Some(19_200), |value| value.as_u64())
            .context("波特率须为整数")?;
        ensure!(
            (1_200..=230_400).contains(&baud_rate),
            "波特率须为 1200 到 230400"
        );
        let parity = match device.parameters.get("parity").map(|value| value.as_str()) {
            None | Some(Some("even")) => Parity::Even,
            Some(Some("odd")) => Parity::Odd,
            Some(Some("none")) => Parity::None,
            _ => anyhow::bail!("校验位应为 even、odd 或 none"),
        };
        let stop_bits = match device
            .parameters
            .get("stop_bits")
            .map(|value| value.as_u64())
        {
            None | Some(Some(1)) => StopBits::One,
            Some(Some(2)) => StopBits::Two,
            _ => anyhow::bail!("停止位应为 1 或 2"),
        };
        Ok(Self {
            port: port_name(&device.address)?,
            baud_rate: baud_rate as u32,
            parity,
            stop_bits,
        })
    }

    pub(super) fn open(&self) -> Result<SerialStream> {
        #[cfg(windows)]
        let path = format!(r"\\.\{}", self.port);
        #[cfg(not(windows))]
        let path = self.port.as_str();
        // The native serial backend opens an exclusive handle. A second session cannot
        // access the same physical port while that handle is held.
        let builder = tokio_serial::new(path, self.baud_rate)
            .data_bits(DataBits::Eight)
            .parity(self.parity)
            .stop_bits(self.stop_bits)
            .flow_control(FlowControl::None);
        let stream =
            SerialStream::open(&builder).with_context(|| format!("无法打开串口 {}", self.port))?;
        stream
            .clear(ClearBuffer::All)
            .context("无法清理串口收发缓冲区")?;
        Ok(stream)
    }
}

/// A custom query has no station field and owns the port independently of Modbus bus sharing.
pub(super) fn validate_port_ownership(project: &Project) -> Result<()> {
    let mut custom_ports = BTreeSet::new();
    let custom_devices = project
        .channels
        .iter()
        .filter(|channel| channel.driver == SERIAL_KEY)
        .flat_map(|channel| &channel.devices);
    for device in custom_devices {
        let port = port_name(&device.address)?;
        ensure!(
            !custom_ports.contains(&port),
            "自定义串口 {port} 只能配置一个设备"
        );
        custom_ports.insert(port);
    }
    let modbus_devices = project
        .channels
        .iter()
        .filter(|channel| channel.driver == "modbus-rtu")
        .flat_map(|channel| &channel.devices);
    for device in modbus_devices {
        let port = port_name(&device.address)?;
        ensure!(
            !custom_ports.contains(&port),
            "自定义串口 {port} 已被 Modbus RTU 使用"
        );
    }
    Ok(())
}

#[cfg(windows)]
fn port_name(address: &str) -> Result<String> {
    let upper = address.trim().to_ascii_uppercase();
    let port = upper.strip_prefix(r"\\.\").unwrap_or(&upper);
    let number = port
        .strip_prefix("COM")
        .context("串口地址应填写 COM 号，例如 COM3")?;
    ensure!(
        !number.is_empty() && number.bytes().all(|digit| digit.is_ascii_digit()),
        "COM 号须为正整数"
    );
    let number: u16 = number.parse().context("COM 号须为正整数")?;
    ensure!(number != 0, "COM 号须为正整数");
    Ok(format!("COM{number}"))
}

#[cfg(not(windows))]
fn port_name(address: &str) -> Result<String> {
    use std::path::{Path, PathBuf};

    let path = Path::new(address);
    ensure!(
        path.is_absolute() && !address.contains('\0'),
        "串口地址应为有效绝对路径"
    );
    // Resolve aliases for present devices. An unplugged device can still be configured.
    let normalized =
        std::fs::canonicalize(path).unwrap_or_else(|_| path.components().collect::<PathBuf>());
    Ok(normalized
        .into_os_string()
        .into_string()
        .unwrap_or_else(|_| address.to_owned()))
}
