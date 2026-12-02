mod address;

use address::tag_address;
use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use rs_snap7::{Address, Area, Client, ClientConfig, Error as S7Error};
use std::{net::SocketAddr, time::Duration};
use wirehub_core::{
    Access, ByteOrder, Channel, Device, DriverInfo, DriverSession, ParameterDefinition,
    ProtocolDriver, Quality, Reading, Tag, TagRead, TagReadError, Value, WriteRejected,
};

const MAX_BATCH_SIZE: usize = 20;
const DEFAULT_RACK: u8 = 0;
const DEFAULT_SLOT: u8 = 1;
const PARAMETERS: &[ParameterDefinition] = &[
    ParameterDefinition {
        key: "rack",
        description: "CPU 机架号（0–7）",
        default: "0",
    },
    ParameterDefinition {
        key: "slot",
        description: "CPU 插槽号（0–31）",
        default: "1",
    },
];

/// Siemens S7 classic driver for absolute memory addresses over ISO-on-TCP.
pub struct SiemensS7;

impl ProtocolDriver for SiemensS7 {
    fn info(&self) -> DriverInfo {
        DriverInfo {
            key: "siemens-s7".into(),
            name: "Siemens S7（经典）".into(),
            writable: true,
            subscriptions: false,
            parameters: PARAMETERS,
        }
    }

    fn validate(&self, channel: &Channel, device: &Device) -> Result<()> {
        Settings::new(channel, device)?;
        for tag in device.tags() {
            let address = tag_address(tag)?;
            ensure!(
                tag.access == Access::ReadOnly || address.area() != Area::Inputs,
                "S7 输入区点位 {} 必须设置为只读",
                tag.address
            );
        }
        Ok(())
    }

    fn session(&self, channel: &Channel, device: &Device) -> Box<dyn DriverSession> {
        Box::new(Session {
            settings: Settings::new(channel, device),
            client: None,
        })
    }
}

struct Settings {
    config: ClientConfig,
    rack: u8,
    slot: u8,
}

impl Settings {
    fn new(channel: &Channel, device: &Device) -> Result<Self> {
        let endpoint: SocketAddr = device
            .address
            .trim()
            .parse()
            .context("S7 设备地址应为 IP:端口，例如 192.168.1.10:102")?;
        ensure!(endpoint.port() != 0, "S7 设备端口应在 1–65535 范围内");
        let rack = cpu_parameter(device, "rack", DEFAULT_RACK, 7)?;
        let slot = cpu_parameter(device, "slot", DEFAULT_SLOT, 31)?;
        let mut config = ClientConfig::new(endpoint, rack, slot)?;
        config.transport.timeout = Duration::from_millis(channel.timeout_ms);
        config.validate().context("S7 连接配置无效")?;
        Ok(Self { config, rack, slot })
    }
}

fn cpu_parameter(device: &Device, key: &str, default: u8, maximum: u8) -> Result<u8> {
    let Some(configured) = device.parameters.get(key) else {
        return Ok(default);
    };
    let number = configured
        .as_u64()
        .and_then(|number| u8::try_from(number).ok())
        .or_else(|| configured.as_str()?.trim().parse::<u8>().ok())
        .filter(|number| *number <= maximum)
        .with_context(|| format!("S7 参数 {key} 应为 0–{maximum} 的整数"))?;
    Ok(number)
}

struct Session {
    settings: Result<Settings>,
    client: Option<Client>,
}

#[async_trait]
impl DriverSession for Session {
    async fn connect(&mut self) -> Result<()> {
        if self.client.is_some() {
            return Ok(());
        }
        let settings = self
            .settings
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error:#}"))?;
        // rs-snap7 leaves automatic recovery disabled, so core owns reconnect timing.
        let client = Client::connect(settings.config.clone())
            .await
            .context("连接 S7 设备失败")?;
        self.client = Some(client);
        Ok(())
    }

    async fn disconnect(&mut self) -> Result<()> {
        if let Some(client) = self.client.take() {
            client.disconnect().await.context("断开 S7 连接失败")?;
        }
        Ok(())
    }

    fn connected(&self) -> bool {
        self.client.is_some()
    }

    fn diagnostics(&self) -> String {
        match &self.settings {
            Ok(settings) => format!(
                "Siemens S7 {} · 机架 {} · 插槽 {}",
                settings.config.transport.endpoint, settings.rack, settings.slot
            ),
            Err(error) => format!("{error:#}"),
        }
    }

    async fn browse(&mut self) -> Result<Vec<String>> {
        bail!("S7 绝对地址由 PLC 点表定义，请手动录入")
    }

    fn max_batch_size(&self) -> usize {
        MAX_BATCH_SIZE
    }

    async fn read_batch(&mut self, tags: &[&Tag]) -> Result<Vec<TagRead>> {
        let client = self.client.as_ref().context("S7 未连接")?;
        let mut readings = Vec::with_capacity(tags.len());
        for chunk in tags.chunks(MAX_BATCH_SIZE) {
            if let Err(error) = read_points(client, chunk, &mut readings).await {
                self.client = None;
                return Err(error);
            }
        }
        Ok(readings)
    }

    async fn write(&mut self, tag: &Tag, value: Value) -> Result<()> {
        let (address, bytes) =
            prepare_write(tag, value).map_err(|error| WriteRejected(format!("{error:#}")))?;
        let client = self.client.as_ref().context("S7 未连接")?;

        // Send BOOL as a single S7-ANY bit item to avoid a client-side read/modify/write.
        let result = match client.write_multi_vars(&[(address, &bytes)]).await {
            Ok(mut replies) if replies.len() == 1 => replies.remove(0),
            Ok(_) => Err(S7Error::Protocol("invalid single-item write reply count")),
            Err(error) => Err(error),
        };
        match result {
            Ok(()) => Ok(()),
            Err(error @ (S7Error::Item(_) | S7Error::Plc(_))) => {
                Err(WriteRejected(format!("S7 写入 {} 被设备拒绝：{error}", tag.address)).into())
            }
            Err(error) => {
                self.client = None;
                Err(error).with_context(|| format!("S7 写入 {} 通信失败", tag.address))
            }
        }
    }
}

/// Read one batch, then restore local validation errors to their original positions.
async fn read_points(client: &Client, tags: &[&Tag], readings: &mut Vec<TagRead>) -> Result<()> {
    let parsed: Vec<_> = tags.iter().map(|tag| tag_address(tag)).collect();
    let addresses: Vec<_> = parsed
        .iter()
        .filter_map(|address| address.as_ref().ok().copied())
        .collect();
    let replies = if addresses.is_empty() {
        Vec::new()
    } else {
        client
            .read_multi_vars(&addresses)
            .await
            .context("S7 读取失败")?
    };
    ensure!(replies.len() == addresses.len(), "S7 读应答条数不匹配");

    let mut replies = replies.into_iter();
    for (tag, address) in tags.iter().zip(parsed) {
        let reading = address.and_then(|_| {
            let bytes = replies.next().context("S7 读应答缺少点位")??;
            let value = Value::decode_scalar(tag.data_type, &bytes, ByteOrder::BigEndian)?;
            Ok(Reading {
                value,
                quality: Quality::Good,
                source_timestamp: None,
            })
        });
        readings.push(reading.map_err(|error| TagReadError(format!("{}：{error:#}", tag.address))));
    }
    Ok(())
}

fn prepare_write(tag: &Tag, value: Value) -> Result<(Address, Vec<u8>)> {
    ensure!(tag.access == Access::ReadWrite, "S7 点位为只读");
    ensure!(
        value.data_type() == tag.data_type,
        "S7 写入值类型与点位类型不匹配"
    );
    let address = tag_address(tag)?;
    ensure!(address.area() != Area::Inputs, "S7 输入区为只读");
    let bytes = value.encode_scalar(ByteOrder::BigEndian)?;
    Ok((address, bytes))
}
