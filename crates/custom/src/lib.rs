mod serial;

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use std::{net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    time::{Instant, sleep_until},
};
use tokio_serial::SerialStream;
use wirehub_core::{
    Access, ByteOrder, Channel, DataType, Device, DriverInfo, DriverSession, FrameDirection,
    FrameObserver, ParameterDefinition, Project, ProtocolDriver, Quality, Reading, Tag, TagRead,
    TagReadError, Value,
};

use serial::SerialSettings;

const TCP_KEY: &str = "custom-tcp";
const SERIAL_KEY: &str = "custom-serial";
const MAX_REQUEST_BYTES: usize = 4096;
const MAX_RESPONSE_BYTES: u64 = 65_536;

const REQUEST_HEX: ParameterDefinition = ParameterDefinition {
    key: "request_hex",
    description: "查询帧十六进制字节（必填）",
    default: "",
};
const RESPONSE_BYTES: ParameterDefinition = ParameterDefinition {
    key: "response_bytes",
    description: "固定响应字节数（必填）",
    default: "",
};
const BYTE_ORDER: ParameterDefinition = ParameterDefinition {
    key: "byte_order",
    description: "标量字节序 little / big",
    default: "little",
};
const TCP_PARAMETERS: &[ParameterDefinition] = &[REQUEST_HEX, RESPONSE_BYTES, BYTE_ORDER];
const SERIAL_PARAMETERS: &[ParameterDefinition] = &[
    REQUEST_HEX,
    RESPONSE_BYTES,
    BYTE_ORDER,
    ParameterDefinition {
        key: "baud_rate",
        description: "串口波特率（bit/s）",
        default: "19200",
    },
    ParameterDefinition {
        key: "parity",
        description: "校验位 even / odd / none",
        default: "even",
    },
    ParameterDefinition {
        key: "stop_bits",
        description: "停止位 1 / 2",
        default: "1",
    },
];

/// Fixed-length binary query over TCP.
pub struct CustomTcp;

/// Fixed-length binary query over a serial port.
pub struct CustomSerial;

impl ProtocolDriver for CustomTcp {
    fn info(&self) -> DriverInfo {
        DriverInfo {
            key: TCP_KEY.into(),
            name: "自定义 TCP/IP".into(),
            writable: false,
            subscriptions: false,
            parameters: TCP_PARAMETERS,
        }
    }

    fn validate(&self, channel: &Channel, device: &Device) -> Result<()> {
        validate(channel, device, Transport::Tcp)
    }

    fn session(&self, channel: &Channel, device: &Device) -> Box<dyn DriverSession> {
        Box::new(Session::new(channel, device, Transport::Tcp))
    }
}

impl ProtocolDriver for CustomSerial {
    fn info(&self) -> DriverInfo {
        DriverInfo {
            key: SERIAL_KEY.into(),
            name: "自定义串口".into(),
            writable: false,
            subscriptions: false,
            parameters: SERIAL_PARAMETERS,
        }
    }

    fn validate(&self, channel: &Channel, device: &Device) -> Result<()> {
        validate(channel, device, Transport::Serial)
    }

    fn validate_project(&self, project: &Project) -> Result<()> {
        serial::validate_port_ownership(project)
    }

    fn session(&self, channel: &Channel, device: &Device) -> Box<dyn DriverSession> {
        Box::new(Session::new(channel, device, Transport::Serial))
    }
}

#[derive(Clone, Copy)]
enum Transport {
    Tcp,
    Serial,
}

enum Endpoint {
    Tcp(SocketAddr),
    Serial(SerialSettings),
}

struct Settings {
    endpoint: Endpoint,
    request: Vec<u8>,
    response_bytes: usize,
    byte_order: ByteOrder,
    response_timeout: Duration,
}

impl Settings {
    fn parse(channel: &Channel, device: &Device, transport: Transport) -> Result<Self> {
        ensure!(channel.parameters.is_empty(), "自定义查询通道无需额外参数");
        let definitions = match transport {
            Transport::Tcp => TCP_PARAMETERS,
            Transport::Serial => SERIAL_PARAMETERS,
        };
        for key in device.parameters.keys() {
            ensure!(
                definitions.iter().any(|parameter| parameter.key == key),
                "未知自定义查询设备参数：{key}"
            );
        }
        let endpoint = match transport {
            Transport::Tcp => {
                let address: SocketAddr =
                    device.address.parse().context("设备地址应为 IP:TCP端口")?;
                ensure!(
                    address.port() != 0 && !address.ip().is_unspecified(),
                    "目标 IP 或 TCP 端口无效"
                );
                Endpoint::Tcp(address)
            }
            Transport::Serial => Endpoint::Serial(SerialSettings::parse(device)?),
        };
        let request = device
            .parameters
            .get("request_hex")
            .and_then(|value| value.as_str())
            .context("请填写十六进制字符串 request_hex")?;
        let response_bytes = device
            .parameters
            .get("response_bytes")
            .and_then(|value| value.as_u64())
            .context("请用整数填写 response_bytes")?;
        ensure!(
            (1..=MAX_RESPONSE_BYTES).contains(&response_bytes),
            "响应长度须为 1 到 {MAX_RESPONSE_BYTES} 字节"
        );
        let byte_order = match device.parameters.get("byte_order") {
            None => ByteOrder::LittleEndian,
            Some(order) => match order.as_str() {
                Some("little") => ByteOrder::LittleEndian,
                Some("big") => ByteOrder::BigEndian,
                _ => anyhow::bail!("byte_order 应为 little 或 big"),
            },
        };
        Ok(Self {
            endpoint,
            request: parse_hex(request)?,
            response_bytes: response_bytes as usize,
            byte_order,
            response_timeout: Duration::from_millis(channel.timeout_ms),
        })
    }
}

fn parse_hex(text: &str) -> Result<Vec<u8>> {
    let mut request = Vec::new();
    for group in text.split_ascii_whitespace() {
        let (pairs, remainder) = group.as_bytes().as_chunks::<2>();
        ensure!(remainder.is_empty(), "每个查询字节须由两个十六进制数字组成");
        ensure!(
            pairs.len() <= MAX_REQUEST_BYTES - request.len(),
            "查询帧不能超过 {MAX_REQUEST_BYTES} 字节"
        );
        for &[high_digit, low_digit] in pairs {
            let high = char::from(high_digit)
                .to_digit(16)
                .context("查询帧包含非十六进制字符")?;
            let low = char::from(low_digit)
                .to_digit(16)
                .context("查询帧包含非十六进制字符")?;
            request.push(((high << 4) | low) as u8);
        }
    }
    ensure!(!request.is_empty(), "查询帧不能为空");
    Ok(request)
}

enum Point {
    Scalar {
        start: usize,
        end: usize,
        data_type: DataType,
    },
    Bit {
        offset: usize,
        bit: u8,
    },
}

impl Point {
    fn parse(tag: &Tag, response_bytes: usize) -> Result<Self> {
        ensure!(tag.access == Access::ReadOnly, "自定义查询 Tag 只读");
        let (kind, position) = tag
            .address
            .split_once(':')
            .context("Tag 地址应为 byte:<偏移> 或 bit:<偏移>.<位号>")?;
        match kind {
            "byte" => {
                let start = decimal(position)?;
                let width = tag
                    .data_type
                    .scalar_width()
                    .context("byte 点位只支持定长标量")?;
                let end = start
                    .checked_add(width)
                    .filter(|&end| end <= response_bytes)
                    .context("点位超出固定响应范围")?;
                Ok(Self::Scalar {
                    start,
                    end,
                    data_type: tag.data_type,
                })
            }
            "bit" => {
                ensure!(tag.data_type == DataType::Bool, "bit 点位使用 Bool");
                let (offset, bit) = position
                    .split_once('.')
                    .context("bit 地址应为 bit:<偏移>.<位号>")?;
                let offset = decimal(offset)?;
                let bit = decimal(bit)?;
                ensure!(offset < response_bytes, "点位超出固定响应范围");
                ensure!(bit <= 7, "位号须为 0 到 7");
                Ok(Self::Bit {
                    offset,
                    bit: bit as u8,
                })
            }
            _ => anyhow::bail!("Tag 地址应为 byte:<偏移> 或 bit:<偏移>.<位号>"),
        }
    }

    fn read(self, response: &[u8], byte_order: ByteOrder) -> TagRead {
        let value = match self {
            Self::Scalar {
                start,
                end,
                data_type,
            } => Value::decode_scalar(data_type, &response[start..end], byte_order)
                .map_err(|error| TagReadError(error.to_string()))?,
            Self::Bit { offset, bit } => Value::Bool(response[offset] & (1 << bit) != 0),
        };
        Ok(Reading {
            value,
            quality: Quality::Good,
            source_timestamp: None,
        })
    }
}

fn decimal(text: &str) -> Result<usize> {
    ensure!(
        !text.is_empty() && text.bytes().all(|digit| digit.is_ascii_digit()),
        "偏移和位号须为非负十进制整数"
    );
    text.parse().context("偏移或位号过大")
}

fn validate(channel: &Channel, device: &Device, transport: Transport) -> Result<()> {
    let settings = Settings::parse(channel, device, transport)?;
    for tag in device.tags() {
        Point::parse(tag, settings.response_bytes)
            .with_context(|| format!("Tag {} ({})", tag.name, tag.address))?;
    }
    Ok(())
}

enum Connection {
    Tcp(TcpStream),
    Serial(SerialStream),
}

struct Session {
    settings: Result<Settings>,
    connection: Option<Connection>,
    serial_reopen_at: Option<Instant>,
    frame_observer: Option<FrameObserver>,
}

impl Session {
    fn new(channel: &Channel, device: &Device, transport: Transport) -> Self {
        Self {
            settings: Settings::parse(channel, device, transport),
            connection: None,
            serial_reopen_at: None,
            frame_observer: None,
        }
    }

    async fn query(&mut self) -> Result<Vec<u8>> {
        let settings = self
            .settings
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error:#}"))?;
        let frame_observer = self.frame_observer.as_ref();
        // Without a transaction identifier or frame marker, partial I/O cannot be resumed.
        // The local connection is dropped when the exchange fails or its future is cancelled.
        let mut connection = self.connection.take().context("自定义查询会话未连接")?;
        let response = match &mut connection {
            Connection::Tcp(stream) => {
                exchange(
                    stream,
                    &settings.request,
                    settings.response_bytes,
                    frame_observer,
                )
                .await?
            }
            Connection::Serial(stream) => {
                let mut recovery = SerialRecovery {
                    reopen_at: &mut self.serial_reopen_at,
                    wait: settings.response_timeout,
                    completed: false,
                };
                let response = exchange(
                    stream,
                    &settings.request,
                    settings.response_bytes,
                    frame_observer,
                )
                .await?;
                recovery.completed = true;
                response
            }
        };
        self.connection = Some(connection);
        Ok(response)
    }
}

struct SerialRecovery<'a> {
    reopen_at: &'a mut Option<Instant>,
    wait: Duration,
    completed: bool,
}

impl Drop for SerialRecovery<'_> {
    fn drop(&mut self) {
        if !self.completed {
            // A late serial reply can outlive a port handle. Allow one response window for
            // the old reply to arrive before reopening and purging the buffers.
            *self.reopen_at = Instant::now().checked_add(self.wait);
        }
    }
}

async fn exchange(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    request: &[u8],
    response_bytes: usize,
    frame_observer: Option<&FrameObserver>,
) -> Result<Vec<u8>> {
    stream
        .write_all(request)
        .await
        .context("发送自定义查询失败")?;
    stream.flush().await.context("刷新自定义查询输出失败")?;
    if let Some(observe) = frame_observer {
        observe(FrameDirection::Tx, request);
    }

    let mut response = vec![0; response_bytes];
    stream
        .read_exact(&mut response)
        .await
        .context("读取固定长度响应失败")?;
    // The fixed response length is the frame boundary. An error or cancelled read skips this callback.
    if let Some(observe) = frame_observer {
        observe(FrameDirection::Rx, &response);
    }
    Ok(response)
}

#[async_trait]
impl DriverSession for Session {
    fn set_frame_observer(&mut self, observer: FrameObserver) -> bool {
        self.frame_observer = Some(observer);
        true
    }

    async fn connect(&mut self) -> Result<()> {
        self.connection.take();
        let settings = self
            .settings
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error:#}"))?;
        let connection = match &settings.endpoint {
            Endpoint::Tcp(endpoint) => {
                let socket = TcpStream::connect(endpoint)
                    .await
                    .with_context(|| format!("无法连接自定义 TCP 设备 {endpoint}"))?;
                socket
                    .set_nodelay(true)
                    .context("设置自定义 TCP_NODELAY 失败")?;
                Connection::Tcp(socket)
            }
            Endpoint::Serial(serial) => {
                if let Some(reopen_at) = self.serial_reopen_at {
                    sleep_until(reopen_at).await;
                }
                let stream = serial.open()?;
                self.serial_reopen_at = None;
                Connection::Serial(stream)
            }
        };
        self.connection = Some(connection);
        Ok(())
    }

    async fn disconnect(&mut self) -> Result<()> {
        self.connection.take();
        Ok(())
    }

    fn connected(&self) -> bool {
        self.connection.is_some()
    }

    fn diagnostics(&self) -> String {
        match &self.settings {
            Ok(settings) => match &settings.endpoint {
                Endpoint::Tcp(address) => format!("自定义二进制 TCP · {address}"),
                Endpoint::Serial(serial) => format!("自定义二进制串口 · {}", serial.port),
            },
            Err(error) => error.to_string(),
        }
    }

    async fn browse(&mut self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    async fn read_batch(&mut self, tags: &[&Tag]) -> Result<Vec<TagRead>> {
        let settings = self
            .settings
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error:#}"))?;
        let byte_order = settings.byte_order;
        let points: Vec<_> = tags
            .iter()
            .map(|tag| {
                Point::parse(tag, settings.response_bytes)
                    .map_err(|error| TagReadError(error.to_string()))
            })
            .collect();
        let response = if points.iter().any(Result::is_ok) {
            self.query().await?
        } else {
            Vec::new()
        };
        Ok(points
            .into_iter()
            .map(|point| point.and_then(|valid_point| valid_point.read(&response, byte_order)))
            .collect())
    }
}
