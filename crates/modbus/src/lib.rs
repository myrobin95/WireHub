mod rtu_trace;
mod serial;
mod tcp_trace;

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::net::TcpStream;
use tokio_modbus::{
    ExceptionCode, Slave,
    client::{self, Client, Reader, Writer},
};
use wirehub_core::*;

pub struct ModbusTcp;

#[derive(Default)]
pub struct ModbusRtu {
    buses: Arc<serial::BusRegistry>,
}

#[derive(Clone, Default)]
struct FrameObserverSlot(Arc<Mutex<Option<FrameObserver>>>);

impl FrameObserverSlot {
    fn set(&self, observer: FrameObserver) {
        let previous = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(observer);
        drop(previous);
    }

    fn get(&self) -> Option<FrameObserver> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

const PARAMETERS: &[ParameterDefinition] = &[
    ParameterDefinition {
        key: "unit_id",
        description: "设备 Unit ID",
        default: "1",
    },
    ParameterDefinition {
        key: "word_order",
        description: "寄存器字序 high_first / low_first",
        default: "high_first",
    },
];

const RTU_PARAMETERS: &[ParameterDefinition] = &[
    ParameterDefinition {
        key: "unit_id",
        description: "从站地址（1–247）",
        default: "1",
    },
    ParameterDefinition {
        key: "word_order",
        description: "寄存器字序 high_first / low_first",
        default: "high_first",
    },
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
    ParameterDefinition {
        key: "response_timeout_ms",
        description: "单帧应答超时（ms）",
        default: "250",
    },
];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Area {
    Coil,
    Discrete,
    Holding,
    Input,
}

impl Area {
    fn is_bit(self) -> bool {
        matches!(self, Self::Coil | Self::Discrete)
    }
    fn limit(self) -> u32 {
        if self.is_bit() { 2000 } else { 125 }
    }
}

struct Point<'a> {
    tag: &'a Tag,
    area: Area,
    start: u16,
    width: u16,
    position: usize,
}

impl<'a> Point<'a> {
    fn parse(tag: &'a Tag, position: usize) -> Result<Self> {
        let (area, offset) = tag
            .address
            .split_once(':')
            .context("地址应为 区域:零基偏移")?;
        let area = match area {
            "coil" => Area::Coil,
            "discrete" => Area::Discrete,
            "holding" => Area::Holding,
            "input" => Area::Input,
            _ => anyhow::bail!("未知 Modbus 区域：{area}"),
        };
        let start = offset.parse::<u16>().context("偏移必须在 0 到 65535")?;
        let width = if area.is_bit() {
            ensure!(tag.data_type == DataType::Bool, "位区使用 Bool");
            1
        } else {
            let bytes = tag.data_type.scalar_width().context("寄存器暂只支持数值")?;
            ensure!(bytes >= 2, "寄存器使用 16/32/64 位数值");
            (bytes / 2) as u16
        };
        ensure!(
            u32::from(start) + u32::from(width) <= 65_536,
            "数据跨越地址范围"
        );
        ensure!(
            tag.access == Access::ReadOnly || matches!(area, Area::Coil | Area::Holding),
            "此区域只读"
        );
        Ok(Self {
            tag,
            area,
            start,
            width,
            position,
        })
    }

    fn end(&self) -> u32 {
        u32::from(self.start) + u32::from(self.width)
    }
}

struct Settings {
    endpoint: Endpoint,
    unit: u8,
    low_first: bool,
}

enum Endpoint {
    Tcp(SocketAddr),
    Rtu {
        framing: serial::Framing,
        response_timeout: Duration,
    },
}

impl Settings {
    fn parse(channel: &Channel, device: &Device, rtu: bool) -> Result<Self> {
        ensure!(channel.parameters.is_empty(), "Modbus 通道无需额外参数");
        let definitions = if rtu { RTU_PARAMETERS } else { PARAMETERS };
        for key in device.parameters.keys() {
            ensure!(
                definitions.iter().any(|parameter| parameter.key == key),
                "未知 Modbus 设备参数：{key}"
            );
        }
        let endpoint = if rtu {
            Endpoint::Rtu {
                framing: serial::Framing::parse(device)?,
                response_timeout: serial::Framing::response_timeout(channel, device)?,
            }
        } else {
            let address: SocketAddr = device.address.parse().context("设备地址应为 IP:端口")?;
            ensure!(
                address.port() != 0 && !address.ip().is_unspecified(),
                "目标 IP 或端口无效"
            );
            Endpoint::Tcp(address)
        };
        let unit = match device.parameters.get("unit_id") {
            Some(unit) => u8::try_from(unit.as_u64().context("Unit ID 应为整数")?)?,
            None => 1,
        };
        ensure!(unit != 0, "WireHub 要求设备应答，Unit ID 不可为广播地址 0");
        ensure!(!rtu || unit <= 247, "Modbus RTU 从站地址须为 1 到 247");
        let low_first = match device
            .parameters
            .get("word_order")
            .map(|value| value.as_str().unwrap_or(""))
        {
            None | Some("high_first") => false,
            Some("low_first") => true,
            _ => anyhow::bail!("无效的 word_order"),
        };
        Ok(Self {
            endpoint,
            unit,
            low_first,
        })
    }
}

impl ProtocolDriver for ModbusTcp {
    fn info(&self) -> DriverInfo {
        DriverInfo {
            key: "modbus-tcp".into(),
            name: "Modbus TCP".into(),
            writable: true,
            subscriptions: false,
            parameters: PARAMETERS,
        }
    }

    fn validate(&self, channel: &Channel, device: &Device) -> Result<()> {
        validate(channel, device, false)
    }

    fn session(&self, channel: &Channel, device: &Device) -> Box<dyn DriverSession> {
        Box::new(Session {
            settings: Settings::parse(channel, device, false),
            transport: None,
            buses: None,
            frame_observer: FrameObserverSlot::default(),
        })
    }
}

impl ProtocolDriver for ModbusRtu {
    fn info(&self) -> DriverInfo {
        DriverInfo {
            key: "modbus-rtu".into(),
            name: "Modbus RTU".into(),
            writable: true,
            subscriptions: false,
            parameters: RTU_PARAMETERS,
        }
    }

    fn validate(&self, channel: &Channel, device: &Device) -> Result<()> {
        validate(channel, device, true)
    }

    fn validate_project(&self, project: &Project) -> Result<()> {
        let mut ports = BTreeMap::new();
        let devices = project
            .channels
            .iter()
            .filter(|channel| channel.driver == "modbus-rtu")
            .flat_map(|channel| &channel.devices);
        for device in devices {
            let framing = serial::Framing::parse(device)?;
            if let Some(previous) = ports.insert(framing.name().to_owned(), framing.clone()) {
                ensure!(
                    previous == framing,
                    "同一串口 {} 的波特率、校验位和停止位必须一致",
                    framing.name()
                );
            }
        }
        Ok(())
    }

    fn session(&self, channel: &Channel, device: &Device) -> Box<dyn DriverSession> {
        Box::new(Session {
            settings: Settings::parse(channel, device, true),
            transport: None,
            buses: Some(self.buses.clone()),
            frame_observer: FrameObserverSlot::default(),
        })
    }
}

fn validate(channel: &Channel, device: &Device, rtu: bool) -> Result<()> {
    Settings::parse(channel, device, rtu)?;
    for tag in device.tags() {
        Point::parse(tag, 0).with_context(|| format!("Tag {} ({})", tag.name, tag.address))?;
    }
    Ok(())
}

enum Transport {
    Tcp(client::Context),
    Rtu {
        bus: Arc<serial::Bus>,
        unit: u8,
        response_timeout: Duration,
        frame_observer: FrameObserverSlot,
    },
}

impl Transport {
    async fn exchange<T>(
        &mut self,
        operation: impl for<'a> FnOnce(&'a mut client::Context) -> serial::Exchange<'a, T>,
    ) -> Result<T> {
        match self {
            Self::Tcp(context) => operation(context).await,
            Self::Rtu {
                bus,
                unit,
                response_timeout,
                frame_observer,
            } => {
                bus.exchange(*unit, *response_timeout, frame_observer.get(), operation)
                    .await
            }
        }
    }

    async fn read_range(
        &mut self,
        area: Area,
        start: u16,
        count: u16,
    ) -> Result<std::result::Result<Vec<u16>, ExceptionCode>> {
        self.exchange(|context| Box::pin(read_range(context, area, start, count)))
            .await
    }
}

struct Session {
    settings: Result<Settings>,
    transport: Option<Transport>,
    buses: Option<Arc<serial::BusRegistry>>,
    frame_observer: FrameObserverSlot,
}

#[async_trait]
impl DriverSession for Session {
    fn set_frame_observer(&mut self, observer: FrameObserver) -> bool {
        self.frame_observer.set(observer);
        true
    }

    async fn connect(&mut self) -> Result<()> {
        let settings = self
            .settings
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error:#}"))?;
        self.transport = Some(match &settings.endpoint {
            Endpoint::Tcp(address) => {
                let stream = TcpStream::connect(address).await?;
                let slave = Slave(settings.unit);
                let stream = tcp_trace::TracedTcp::new(stream, self.frame_observer.clone());
                let context = client::tcp::attach_slave(stream, slave);
                Transport::Tcp(context)
            }
            Endpoint::Rtu {
                framing,
                response_timeout,
            } => {
                let bus = self
                    .buses
                    .as_ref()
                    .context("缺少 Modbus RTU 串口管理")?
                    .lease(framing)?;
                bus.open().await?;
                Transport::Rtu {
                    bus,
                    unit: settings.unit,
                    response_timeout: *response_timeout,
                    frame_observer: self.frame_observer.clone(),
                }
            }
        });
        Ok(())
    }

    async fn disconnect(&mut self) -> Result<()> {
        if let Some(Transport::Tcp(mut context)) = self.transport.take() {
            context.disconnect().await?;
        }
        Ok(())
    }

    fn connected(&self) -> bool {
        self.transport.is_some()
    }

    fn diagnostics(&self) -> String {
        match &self.settings {
            Ok(settings) => match &settings.endpoint {
                Endpoint::Tcp(address) => format!("Modbus TCP {address} · Unit {}", settings.unit),
                Endpoint::Rtu { framing, .. } => {
                    format!("Modbus RTU {} · 从站 {}", framing.name(), settings.unit)
                }
            },
            Err(error) => format!("{error:#}"),
        }
    }

    async fn browse(&mut self) -> Result<Vec<String>> {
        anyhow::bail!("Modbus 地址由设备点表定义")
    }

    fn max_batch_size(&self) -> usize {
        // Cap sparse RTU batches so a single device cannot queue a long chain of serial requests.
        if self.buses.is_some() { 16 } else { usize::MAX }
    }

    async fn read_batch(&mut self, tags: &[&Tag]) -> Result<Vec<TagRead>> {
        let transport = self.transport.as_mut().context("Modbus 未连接")?;
        let low_first = self
            .settings
            .as_ref()
            .is_ok_and(|settings| settings.low_first);
        let mut points = tags
            .iter()
            .enumerate()
            .map(|(position, tag)| Point::parse(tag, position))
            .collect::<Result<Vec<_>>>()?;
        points.sort_by_key(|point| (point.area, point.start));
        let mut output = Vec::with_capacity(points.len());
        let mut remaining = points.as_slice();
        while let Some(first) = remaining.first() {
            let mut end = first.end();
            let mut count = 1;
            // Only merge touching ranges. Reading gaps can fail on devices with sparse address maps.
            for candidate in &remaining[1..] {
                let combined_end = end.max(candidate.end());
                if candidate.area != first.area
                    || u32::from(candidate.start) > end
                    || combined_end - u32::from(first.start) > first.area.limit()
                {
                    break;
                }
                end = combined_end;
                count += 1;
            }
            let group = &remaining[..count];
            let batch = transport
                .read_range(
                    first.area,
                    first.start,
                    (end - u32::from(first.start)) as u16,
                )
                .await?;
            match batch {
                Ok(words) => decode_group(group, first.start, &words, low_first, &mut output),
                Err(ExceptionCode::IllegalDataAddress) if group.len() > 1 => {
                    // Devices usually return just one exception for the range. Retry as individual reads
                    // to preserve the quality of neighbors when a single address is absent.
                    for point in group {
                        match transport
                            .read_range(point.area, point.start, point.width)
                            .await?
                        {
                            Ok(words) => decode_group(
                                std::slice::from_ref(point),
                                point.start,
                                &words,
                                low_first,
                                &mut output,
                            ),
                            Err(error) => {
                                output.push((point.position, Err(TagReadError(error.to_string()))))
                            }
                        }
                    }
                }
                Err(error) => output.extend(
                    group
                        .iter()
                        .map(|point| (point.position, Err(TagReadError(error.to_string())))),
                ),
            }
            remaining = &remaining[count..];
        }
        output.sort_by_key(|(position, _)| *position);
        Ok(output.into_iter().map(|(_, value)| value).collect())
    }

    async fn write(&mut self, tag: &Tag, value: Value) -> Result<()> {
        let rejected = |error: anyhow::Error| WriteRejected(format!("{error:#}"));
        let point = Point::parse(tag, 0).map_err(rejected)?;
        if tag.access != Access::ReadWrite || value.data_type() != tag.data_type {
            return Err(WriteRejected("地址只读或数值类型不匹配".into()).into());
        }
        let transport = self.transport.as_mut().context("Modbus 未连接")?;
        let operation = match value {
            Value::Bool(value) => WriteOperation::Coil(value),
            value => {
                let bytes = value
                    .encode_scalar(ByteOrder::BigEndian)
                    .map_err(rejected)?;
                let mut words: Vec<_> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .map(u16::from_be_bytes)
                    .collect();
                if self
                    .settings
                    .as_ref()
                    .is_ok_and(|settings| settings.low_first)
                {
                    words.reverse();
                }
                WriteOperation::Registers(words)
            }
        };
        let response = transport
            .exchange(|context| Box::pin(send_write(context, point.start, operation)))
            .await?;
        response.map_err(|error| WriteRejected(error.to_string()))?;
        Ok(())
    }
}

enum WriteOperation {
    Coil(bool),
    Registers(Vec<u16>),
}

async fn send_write(
    context: &mut client::Context,
    start: u16,
    operation: WriteOperation,
) -> Result<std::result::Result<(), ExceptionCode>> {
    Ok(match operation {
        WriteOperation::Coil(value) => context.write_single_coil(start, value).await?,
        WriteOperation::Registers(words) if words.len() == 1 => {
            context.write_single_register(start, words[0]).await?
        }
        WriteOperation::Registers(words) => context.write_multiple_registers(start, &words).await?,
    })
}

async fn read_range(
    context: &mut client::Context,
    area: Area,
    start: u16,
    count: u16,
) -> Result<std::result::Result<Vec<u16>, ExceptionCode>> {
    let words = match area {
        Area::Coil => context
            .read_coils(start, count)
            .await?
            .map(|bits| bits.into_iter().map(u16::from).collect()),
        Area::Discrete => context
            .read_discrete_inputs(start, count)
            .await?
            .map(|bits| bits.into_iter().map(u16::from).collect()),
        Area::Holding => context.read_holding_registers(start, count).await?,
        Area::Input => context.read_input_registers(start, count).await?,
    };
    if let Ok(words) = &words {
        ensure!(words.len() == usize::from(count), "Modbus 返回数据长度异常");
    }
    Ok(words)
}

fn decode_group(
    points: &[Point<'_>],
    start: u16,
    words: &[u16],
    low_first: bool,
    output: &mut Vec<(usize, TagRead)>,
) {
    for point in points {
        let offset = usize::from(point.start - start);
        let slice = &words[offset..offset + usize::from(point.width)];
        let value = if point.area.is_bit() {
            Ok(Value::Bool(slice[0] != 0))
        } else {
            // Modbus always transmits each register big-endian. Only the register order is configurable.
            let mut registers = slice.to_vec();
            if low_first {
                registers.reverse();
            }
            let bytes: Vec<_> = registers.into_iter().flat_map(u16::to_be_bytes).collect();
            Value::decode_scalar(point.tag.data_type, &bytes, ByteOrder::BigEndian)
        };
        output.push((
            point.position,
            value
                .map(|value| Reading {
                    value,
                    quality: Quality::Good,
                    source_timestamp: None,
                })
                .map_err(|error| TagReadError(format!("{error:#}"))),
        ));
    }
}
