mod protocol;

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use std::net::SocketAddr;
use tokio::net::TcpStream;
use wirehub_core::{
    Access, ByteOrder, Channel, DataType, Device, DriverInfo, DriverSession, FrameObserver,
    ProtocolDriver, Quality, Reading, Tag, TagRead, TagReadError, Value, WriteRejected,
};

use protocol::{Command, Reply};

/// Mitsubishi MELSEC MC Protocol / SLMP binary 3E TCP driver.
pub struct MitsubishiMc;

impl ProtocolDriver for MitsubishiMc {
    fn info(&self) -> DriverInfo {
        DriverInfo {
            key: "mitsubishi-mc".into(),
            name: "Mitsubishi MELSEC MC / SLMP".into(),
            writable: true,
            subscriptions: false,
            parameters: &[],
        }
    }

    fn validate(&self, channel: &Channel, device: &Device) -> Result<()> {
        Settings::parse(channel, device)?;
        for tag in device.tags() {
            Point::parse(tag, 0).with_context(|| format!("Tag {} ({})", tag.name, tag.address))?;
        }
        Ok(())
    }

    fn session(&self, channel: &Channel, device: &Device) -> Box<dyn DriverSession> {
        Box::new(Session {
            settings: Settings::parse(channel, device),
            socket: None,
            frame_observer: None,
        })
    }
}

struct Settings {
    endpoint: SocketAddr,
    monitoring_timer: u16,
}

impl Settings {
    fn parse(channel: &Channel, device: &Device) -> Result<Self> {
        ensure!(channel.parameters.is_empty(), "MC 通道无需额外参数");
        ensure!(device.parameters.is_empty(), "MC 设备无需额外参数");
        let endpoint: SocketAddr = device
            .address
            .parse()
            .context("MC 设备地址应为 IP:TCP端口")?;
        ensure!(
            endpoint.port() != 0 && !endpoint.ip().is_unspecified(),
            "MC 目标 IP 或 TCP 端口无效"
        );
        // The PLC timer is measured in 250 ms units. Use the direct-station range and leave
        // room for the host to receive the reply before its deadline when possible.
        let monitoring_timer = (channel.timeout_ms.saturating_sub(1) / 250).clamp(1, 40) as u16;
        Ok(Self {
            endpoint,
            monitoring_timer,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum DeviceArea {
    DataRegister,
    LinkRegister,
    InternalRelay,
    LinkRelay,
    Input,
    Output,
}

impl DeviceArea {
    fn parse(prefix: u8) -> Result<Self> {
        match prefix.to_ascii_uppercase() {
            b'D' => Ok(Self::DataRegister),
            b'W' => Ok(Self::LinkRegister),
            b'M' => Ok(Self::InternalRelay),
            b'B' => Ok(Self::LinkRelay),
            b'X' => Ok(Self::Input),
            b'Y' => Ok(Self::Output),
            _ => anyhow::bail!("MC 地址应以 D、W、M、B、X 或 Y 开头"),
        }
    }

    fn radix(self) -> u32 {
        match self {
            Self::DataRegister | Self::InternalRelay => 10,
            _ => 16,
        }
    }

    fn code(self) -> u8 {
        match self {
            Self::DataRegister => 0xA8,
            Self::LinkRegister => 0xB4,
            Self::InternalRelay => 0x90,
            Self::LinkRelay => 0xA0,
            Self::Input => 0x9C,
            Self::Output => 0x9D,
        }
    }

    fn is_bit(self) -> bool {
        !matches!(self, Self::DataRegister | Self::LinkRegister)
    }

    fn read_limit(self) -> u32 {
        if self.is_bit() { 7168 } else { 960 }
    }
}

struct Point<'a> {
    tag: &'a Tag,
    position: usize,
    range: DeviceRange,
}

impl<'a> Point<'a> {
    fn parse(tag: &'a Tag, position: usize) -> Result<Self> {
        let (&prefix, offset) = tag
            .address
            .as_bytes()
            .split_first()
            .context("MC 地址不能为空")?;
        let area = DeviceArea::parse(prefix)?;
        let radix = area.radix();
        ensure!(
            !offset.is_empty()
                && offset
                    .iter()
                    .all(|&digit| char::from(digit).is_digit(radix)),
            "MC 设备编号应为 {radix} 进制数字"
        );
        let start = u32::from_str_radix(&tag.address[1..], radix).context("MC 设备编号过大")?;
        let count = if area.is_bit() {
            ensure!(tag.data_type == DataType::Bool, "MC 位设备使用 Bool");
            1
        } else {
            let bytes = tag
                .data_type
                .scalar_width()
                .context("MC 字设备只支持定长数值")?;
            ensure!(bytes >= 2, "MC 字设备使用 16/32/64 位数值");
            (bytes / 2) as u16
        };
        let range = DeviceRange { area, start, count };
        ensure!(
            start <= 0xFF_FFFF && range.end() <= 0x100_0000,
            "MC 点位超出 24 位地址范围"
        );
        ensure!(
            area != DeviceArea::Input || tag.access == Access::ReadOnly,
            "MC 输入区 X 只读"
        );
        Ok(Self {
            tag,
            position,
            range,
        })
    }

    fn decode(&self, batch_start: u32, data: &[u8]) -> TagRead {
        let offset = (self.range.start - batch_start) as usize;
        let value = if self.range.area.is_bit() {
            // Binary bit responses contain two points per byte, high nibble first.
            let shift = if offset.is_multiple_of(2) { 4 } else { 0 };
            Value::Bool(((data[offset / 2] >> shift) & 0x0F) == 1)
        } else {
            let start = offset * 2;
            let end = start + usize::from(self.range.count) * 2;
            Value::decode_scalar(
                self.tag.data_type,
                &data[start..end],
                ByteOrder::LittleEndian,
            )
            .map_err(|error| TagReadError(error.to_string()))?
        };
        Ok(Reading {
            value,
            quality: Quality::Good,
            source_timestamp: None,
        })
    }
}

#[derive(Clone, Copy)]
struct DeviceRange {
    area: DeviceArea,
    start: u32,
    count: u16,
}

impl DeviceRange {
    fn end(self) -> u32 {
        self.start + u32::from(self.count)
    }

    fn include(&mut self, next: Self) -> bool {
        if self.area != next.area || next.start > self.end() {
            return false;
        }
        let count = self.end().max(next.end()) - self.start;
        if count > self.area.read_limit() {
            return false;
        }
        self.count = count as u16;
        true
    }
}

struct Session {
    settings: Result<Settings>,
    socket: Option<TcpStream>,
    frame_observer: Option<FrameObserver>,
}

impl Session {
    fn settings(&self) -> Result<&Settings> {
        self.settings
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error:#}"))
    }

    async fn transfer(
        &mut self,
        command: Command,
        range: DeviceRange,
        data: &[u8],
    ) -> Result<Reply> {
        let timer = self.settings()?.monitoring_timer;
        // A 3E frame has no request identifier. Keep the socket out of the session until a
        // complete reply arrives so a dropped future or malformed reply cannot poison the next request.
        let mut socket = self.socket.take().context("MC 会话未连接")?;
        let reply = protocol::exchange(
            &mut socket,
            timer,
            command,
            range,
            data,
            self.frame_observer.as_ref(),
        )
        .await?;
        self.socket = Some(socket);
        Ok(reply)
    }
}

#[async_trait]
impl DriverSession for Session {
    async fn connect(&mut self) -> Result<()> {
        self.socket.take();
        let endpoint = self.settings()?.endpoint;
        let socket = TcpStream::connect(endpoint)
            .await
            .with_context(|| format!("连接 MC 设备 {endpoint} 失败"))?;
        socket
            .set_nodelay(true)
            .context("设置 MC TCP_NODELAY 失败")?;
        self.socket = Some(socket);
        Ok(())
    }

    async fn disconnect(&mut self) -> Result<()> {
        self.socket.take();
        Ok(())
    }

    fn connected(&self) -> bool {
        self.socket.is_some()
    }

    fn set_frame_observer(&mut self, observer: FrameObserver) -> bool {
        self.frame_observer = Some(observer);
        true
    }

    fn diagnostics(&self) -> String {
        self.settings()
            .map(|settings| format!("MC / SLMP 二进制 3E TCP · {}", settings.endpoint))
            .unwrap_or_else(|error| error.to_string())
    }

    async fn browse(&mut self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    fn max_batch_size(&self) -> usize {
        // The host applies one deadline per batch. Limit how many sequential requests a sparse
        // set of addresses can produce under that deadline.
        16
    }

    async fn read_batch(&mut self, tags: &[&Tag]) -> Result<Vec<TagRead>> {
        let mut readings: Vec<Option<TagRead>> = tags.iter().map(|_| None).collect();
        let mut points = Vec::with_capacity(tags.len());
        for (position, tag) in tags.iter().enumerate() {
            match Point::parse(tag, position) {
                Ok(point) => points.push(point),
                Err(error) => readings[position] = Some(Err(TagReadError(error.to_string()))),
            }
        }
        points.sort_unstable_by_key(|point| (point.range.area, point.range.start));

        let mut pending = points.as_slice();
        while let Some(first) = pending.first() {
            let mut range = first.range;
            let included = 1 + pending[1..]
                .iter()
                .take_while(|point| range.include(point.range))
                .count();
            let (batch, rest) = pending.split_at(included);
            pending = rest;
            match self.transfer(Command::Read, range, &[]).await? {
                Reply::Data(data) => {
                    for point in batch {
                        readings[point.position] = Some(point.decode(range.start, &data));
                    }
                }
                Reply::Rejected(message) => {
                    for point in batch {
                        readings[point.position] = Some(Err(TagReadError(message.clone())));
                    }
                }
            }
        }
        readings
            .into_iter()
            .map(|reading| reading.context("MC 批次缺少点位结果"))
            .collect()
    }

    async fn write(&mut self, tag: &Tag, value: Value) -> Result<()> {
        let point = Point::parse(tag, 0).map_err(|error| WriteRejected(error.to_string()))?;
        if tag.access != Access::ReadWrite || value.data_type() != tag.data_type {
            return Err(WriteRejected("MC Tag 只读或写入类型不匹配".into()).into());
        }
        let data = match value {
            // An odd point count leaves the trailing nibble at zero.
            Value::Bool(value) => vec![u8::from(value) << 4],
            _ => value
                .encode_scalar(ByteOrder::LittleEndian)
                .map_err(|error| WriteRejected(error.to_string()))?,
        };
        match self.transfer(Command::Write, point.range, &data).await? {
            Reply::Data(_) => Ok(()),
            Reply::Rejected(message) => Err(WriteRejected(message).into()),
        }
    }
}
