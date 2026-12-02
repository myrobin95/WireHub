use ads::client::{ReadRequest, WriteRequest};
use ads::{AmsAddr, AmsNetId, Client, Source, Timeouts, index};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use std::{
    collections::BTreeMap,
    net::{SocketAddr, SocketAddrV4},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::{
    sync::{Mutex as AsyncMutex, Semaphore, mpsc, oneshot},
    task::JoinHandle,
};
use wirehub_core::*;

mod notifications;
use notifications::NotificationPump;

const MAX_SESSIONS: usize = 16;
const SUM_LIMIT: usize = 64;
const PARAMETERS: &[ParameterDefinition] = &[
    ParameterDefinition {
        key: "ams_net_id",
        description: "目标 AMS Net ID",
        default: "",
    },
    ParameterDefinition {
        key: "ads_port",
        description: "目标 ADS Port",
        default: "851",
    },
    ParameterDefinition {
        key: "source_ams_net_id",
        description: "路由中配置的本机 AMS Net ID",
        default: "自动",
    },
    ParameterDefinition {
        key: "source_ads_port",
        description: "本机 ADS Port",
        default: "58913",
    },
    ParameterDefinition {
        key: "notifications",
        description: "使用 ADS 原生变化通知",
        default: "false",
    },
];

type SessionGates = Arc<Mutex<BTreeMap<(SocketAddrV4, AmsAddr), Weak<AsyncMutex<()>>>>>;
type Job = Box<dyn FnOnce(&mut Connection) + Send>;

pub struct BeckhoffAds {
    slots: Arc<Semaphore>,
    gates: SessionGates,
}

impl Default for BeckhoffAds {
    fn default() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(MAX_SESSIONS)),
            gates: Default::default(),
        }
    }
}

struct Settings {
    endpoint: SocketAddrV4,
    target: AmsAddr,
    source: Source,
    io_timeout: Duration,
    notifications: bool,
}

impl Settings {
    fn parse(channel: &Channel, device: &Device) -> Result<Self> {
        ensure!(channel.parameters.is_empty(), "ADS 通道无需额外参数");
        ensure!(
            device
                .parameters
                .keys()
                .all(|key| PARAMETERS.iter().any(|def| def.key == key)),
            "未知 ADS 设备参数"
        );
        let host = device
            .address
            .parse::<SocketAddr>()
            .context("ADS 设备地址应为 IPv4:TCP端口")?;
        let SocketAddr::V4(endpoint) = host else {
            anyhow::bail!("ADS 设备地址需要 IPv4");
        };
        ensure!(
            endpoint.port() != 0 && !endpoint.ip().is_unspecified(),
            "ADS 目标 IP 或 TCP 端口无效"
        );
        let net_id = parse_net_id(
            device
                .parameters
                .get("ams_net_id")
                .and_then(|value| value.as_str())
                .context("请填写目标 ams_net_id")?,
        )?;
        let target = AmsAddr::new(net_id, port(&device.parameters, "ads_port", 851)?);
        let source = match device.parameters.get("source_ams_net_id") {
            Some(value) => Source::Addr(AmsAddr::new(
                parse_net_id(value.as_str().context("source_ams_net_id 应为字符串")?)?,
                port(&device.parameters, "source_ads_port", 58913)?,
            )),
            None => {
                ensure!(
                    !device.parameters.contains_key("source_ads_port"),
                    "指定 source_ads_port 需要 source_ams_net_id"
                );
                Source::Auto
            }
        };
        ensure!(
            channel.timeout_ms <= 10_000,
            "ADS 请求超时不能超过 10000 ms"
        );
        // Both send and reply can consume time. Leave margin for the outer session deadline.
        let io_timeout = Duration::from_millis((channel.timeout_ms / 2).max(5));
        let notifications = match device.parameters.get("notifications") {
            Some(value) => value.as_bool().context("notifications 应为布尔值")?,
            None => false,
        };
        Ok(Self {
            endpoint,
            target,
            source,
            io_timeout,
            notifications,
        })
    }
}

fn port(parameters: &Parameters, key: &str, default: u16) -> Result<u16> {
    let Some(value) = parameters.get(key) else {
        return Ok(default);
    };
    let port = u16::try_from(value.as_u64().with_context(|| format!("{key} 应为整数"))?)?;
    ensure!(port != 0, "{key} 不可为 0");
    Ok(port)
}

fn parse_net_id(text: &str) -> Result<AmsNetId> {
    let parts = text
        .split('.')
        .map(str::parse::<u8>)
        .collect::<Result<Vec<_>, _>>()?;
    let parts: [u8; 6] = parts
        .try_into()
        .map_err(|_| anyhow::anyhow!("AMS Net ID 需要六段数字"))?;
    let net_id = AmsNetId(parts);
    ensure!(!net_id.is_zero(), "AMS Net ID 不能全为 0");
    Ok(net_id)
}

impl ProtocolDriver for BeckhoffAds {
    fn info(&self) -> DriverInfo {
        DriverInfo {
            key: "beckhoff-ads".into(),
            name: "Beckhoff ADS".into(),
            writable: true,
            subscriptions: true,
            parameters: PARAMETERS,
        }
    }

    fn validate(&self, channel: &Channel, device: &Device) -> Result<()> {
        Settings::parse(channel, device)?;
        for tag in device.tags() {
            ensure!(
                tag.data_type.scalar_width().is_some(),
                "ADS Tag {} 暂只支持 BOOL 和定长数值",
                tag.name
            );
            ensure!(
                !tag.address.trim().is_empty()
                    && tag.address.trim() == tag.address
                    && !tag.address.contains('\0')
                    && tag.address.len() <= 255,
                "ADS Tag {} 符号名无效",
                tag.name
            );
        }
        Ok(())
    }

    fn session(&self, channel: &Channel, device: &Device) -> Box<dyn DriverSession> {
        Box::new(Session {
            settings: Settings::parse(channel, device),
            slots: self.slots.clone(),
            gates: self.gates.clone(),
            worker: None,
            jobs: None,
            notifications: None,
            summary: String::new(),
        })
    }
}

struct Session {
    settings: Result<Settings>,
    slots: Arc<Semaphore>,
    gates: SessionGates,
    worker: Option<JoinHandle<()>>,
    jobs: Option<mpsc::Sender<Job>>,
    notifications: Option<NotificationPump>,
    summary: String,
}

impl Session {
    async fn request<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (send, reply) = oneshot::channel();
        let job: Job = Box::new(move |connection| {
            if !send.is_closed() {
                let _ = send.send(work(connection));
            }
        });
        let jobs = self.jobs.as_ref().context("ADS 会话未连接")?;
        jobs.try_send(job)
            .map_err(|_| anyhow::anyhow!("ADS 工作线程已关闭或忙"))?;
        reply.await.context("ADS 工作线程未返回应答")?
    }
}

#[async_trait]
impl DriverSession for Session {
    async fn connect(&mut self) -> Result<()> {
        let settings = self
            .settings
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error:#}"))?;
        let endpoint = settings.endpoint;
        let target = settings.target;
        let source = settings.source;
        let timeouts = Timeouts::new(settings.io_timeout);
        let gate = {
            let mut gates = self.gates.lock().expect("ADS 会话登记表锁");
            gates.retain(|_, session| session.strong_count() > 0);
            let entry = gates.entry((endpoint, target)).or_default();
            entry.upgrade().unwrap_or_else(|| {
                let gate = Arc::new(AsyncMutex::new(()));
                *entry = Arc::downgrade(&gate);
                gate
            })
        };
        let device_guard = gate.lock_owned().await;
        let slot = self
            .slots
            .clone()
            .try_acquire_owned()
            .context("ADS 后台会话已达上限（16）")?;
        let (jobs, mut queue) = mpsc::channel::<Job>(1);
        let (ready, connected) = oneshot::channel();
        // The worker owns the client and the endpoint guard until it closes the socket. An async
        // timeout cannot interrupt synchronous ADS I/O, and a retry must not overlap that worker.
        self.worker = Some(tokio::task::spawn_blocking(move || {
            let (_device_guard, _slot) = (device_guard, slot);
            let opened = Connection::open(endpoint, target, timeouts, source);
            let mut connection = match opened {
                Ok(connection) => connection,
                Err(error) => {
                    let _ = ready.send(Err(error));
                    return;
                }
            };
            if ready.send(Ok(connection.summary.clone())).is_ok() {
                while let Some(job) = queue.blocking_recv() {
                    job(&mut connection);
                }
            }
            connection.release_notifications();
            connection.release_handles();
        }));
        self.jobs = Some(jobs);
        self.summary = connected.await.context("ADS 后台会话启动失败")??;
        Ok(())
    }

    async fn disconnect(&mut self) -> Result<()> {
        self.jobs.take();
        if let Some(pump) = self.notifications.take() {
            pump.stop().await;
        }
        if let Some(worker) = self.worker.take() {
            worker.await.context("ADS 工作线程异常退出")?;
        }
        Ok(())
    }

    fn connected(&self) -> bool {
        self.jobs.as_ref().is_some_and(|jobs| !jobs.is_closed()) && !self.summary.is_empty()
    }
    fn diagnostics(&self) -> String {
        self.summary.clone()
    }

    async fn browse(&mut self) -> Result<Vec<String>> {
        self.request(|connection| connection.browse()).await
    }

    fn max_batch_size(&self) -> usize {
        SUM_LIMIT
    }

    async fn read_batch(&mut self, tags: &[&Tag]) -> Result<Vec<TagRead>> {
        let tags: Vec<_> = tags
            .iter()
            .map(|tag| (tag.address.clone(), tag.data_type))
            .collect();
        self.request(move |connection| connection.read(&tags)).await
    }

    async fn subscribe(
        &mut self,
        device: &Device,
        updates: mpsc::Sender<(String, TagRead)>,
    ) -> Result<Vec<String>> {
        if !self
            .settings
            .as_ref()
            .is_ok_and(|settings| settings.notifications)
        {
            return Ok(Vec::new());
        }
        ensure!(self.notifications.is_none(), "ADS 会话已经注册通知");
        let (accepted, pump) = self
            .request({
                let tags = notifications::select_tags(device);
                move |connection| connection.register_notifications(tags, updates)
            })
            .await?;
        if !accepted.is_empty() {
            self.summary
                .push_str(&format!(" · {} 点订阅", accepted.len()));
        }
        self.notifications = pump;
        Ok(accepted)
    }

    async fn write(&mut self, tag: &Tag, value: Value) -> Result<()> {
        if tag.access != Access::ReadWrite || tag.data_type != value.data_type() {
            return Err(WriteRejected("地址只读或数值类型不匹配".into()).into());
        }
        let address = tag.address.clone();
        self.request(move |connection| connection.write(&address, value))
            .await
    }
}

#[derive(Clone, Copy)]
struct Symbol {
    handle: u32,
    size: usize,
    base_type: u32,
    read_only: bool,
}

impl Symbol {
    fn validate(self, kind: DataType) -> Result<()> {
        let code = match kind {
            DataType::Bool => 33,
            DataType::Int16 => 2,
            DataType::UInt16 => 18,
            DataType::Int32 => 3,
            DataType::UInt32 => 19,
            DataType::Int64 => 20,
            DataType::UInt64 => 21,
            DataType::Float => 4,
            DataType::Double => 5,
            DataType::String | DataType::ByteArray => anyhow::bail!("不支持此 PLC 数据类型"),
        };
        ensure!(
            self.base_type == code && kind.scalar_width() == Some(self.size),
            "PLC 符号类型或长度与配置不一致（ADS type {}，{} 字节）",
            self.base_type,
            self.size
        );
        Ok(())
    }
}

struct Connection {
    client: Client,
    target: AmsAddr,
    summary: String,
    symbols: BTreeMap<String, Symbol>,
    notification_handles: Vec<ads::notif::Handle>,
}

impl Connection {
    fn open(
        endpoint: SocketAddrV4,
        target: AmsAddr,
        timeouts: Timeouts,
        source: Source,
    ) -> Result<Self> {
        let client = Client::new(endpoint, timeouts, source).context("连接 ADS TCP 路由器失败")?;
        client
            .device(target)
            .get_state()
            .context("读取 ADS Runtime 状态失败，请检查 AMS 路由和 ADS Port")?;
        let summary = format!(
            "Beckhoff ADS {endpoint} · {target} · 本机 {}",
            client.source()
        );
        Ok(Self {
            client,
            target,
            summary,
            symbols: BTreeMap::new(),
            notification_handles: Vec::new(),
        })
    }

    fn browse(&self) -> Result<Vec<String>> {
        const MAX_SYMBOL_TABLE: usize = 8 * 1024 * 1024;
        let device = self.client.device(self.target);
        let mut descriptor = [0; 64];
        device.read_exact(index::SYM_UPLOAD_INFO2, 0, &mut descriptor)?;
        let length = field(&descriptor, 4) as usize;
        ensure!(
            length <= MAX_SYMBOL_TABLE,
            "PLC 符号表超过 8 MiB，可按点表手工配置"
        );
        if length == 0 {
            return Ok(Vec::new());
        }
        let mut payload = vec![0u8; length];
        device.read_exact(index::SYM_UPLOAD, 0, &mut payload)?;
        let mut rest = payload.as_slice();
        let mut symbols = Vec::new();
        // Each variable-size entry contains the total length, a fixed 30-byte header
        // and three zero-terminated strings. Only the symbol name is needed for browsing.
        while !rest.is_empty() {
            ensure!(rest.len() >= 30, "PLC 符号表报文不完整");
            let size = field(rest, 0) as usize;
            ensure!((31..=rest.len()).contains(&size), "PLC 符号表条目长度无效");
            let (entry, next) = rest.split_at(size);
            let name_length = u16::from_le_bytes([entry[24], entry[25]]) as usize;
            ensure!(
                30 + name_length < size && entry[30 + name_length] == 0,
                "PLC 符号名长度无效"
            );
            if let Ok(name) = std::str::from_utf8(&entry[30..30 + name_length]) {
                symbols.push(name.to_owned());
            }
            rest = next;
        }
        symbols.sort_unstable();
        symbols.dedup();
        Ok(symbols)
    }

    fn symbol(&mut self, name: &str) -> Result<Symbol> {
        if let Some(symbol) = self.symbols.get(name) {
            return Ok(*symbol);
        }
        let device = self.client.device(self.target);
        let mut entry = [0u8; 2048];
        let mut name_bytes = name.as_bytes().to_vec();
        name_bytes.push(0);
        let length = device.write_read(index::GET_SYMINFO_BYNAME_EX, 0, &name_bytes, &mut entry)?;
        // AdsSymbolEntry starts with five little-endian DWORDs, then flags and string lengths.
        ensure!(
            (30..=entry.len()).contains(&length)
                && (30..=length).contains(&(field(&entry, 0) as usize)),
            "ADS 符号描述长度无效"
        );
        let flags = u16::from_le_bytes([entry[20], entry[21]]);
        let array_dimensions = u16::from_le_bytes([entry[22], entry[23]]);
        ensure!(
            flags & 0x02 == 0 && array_dimensions == 0,
            "仅支持字节对齐的标量符号"
        );
        let mut handle = [0; 4];
        device.write_read_exact(index::GET_SYMHANDLE_BYNAME, 0, &name_bytes, &mut handle)?;
        let symbol = Symbol {
            handle: u32::from_le_bytes(handle),
            size: field(&entry, 12) as usize,
            base_type: field(&entry, 16),
            read_only: flags & 0x20 != 0,
        };
        self.symbols.insert(name.to_owned(), symbol);
        Ok(symbol)
    }

    fn read(&mut self, tags: &[(String, DataType)]) -> Result<Vec<TagRead>> {
        let mut output = Vec::with_capacity(tags.len());
        for group in tags.chunks(SUM_LIMIT) {
            let mut points = Vec::with_capacity(group.len());
            for (name, kind) in group {
                match self.symbol(name).and_then(|symbol| {
                    symbol.validate(*kind)?;
                    Ok(symbol)
                }) {
                    Ok(symbol) => points.push(Ok((symbol, *kind, vec![0; symbol.size]))),
                    Err(error) if is_transport_error(&error) => return Err(error),
                    Err(error) => points.push(Err(TagReadError(format!("{error:#}")))),
                }
            }
            let mut requests: Vec<_> = points
                .iter_mut()
                .filter_map(|entry| entry.as_mut().ok())
                .map(|(symbol, _, bytes)| {
                    ReadRequest::new(index::RW_SYMVAL_BYHANDLE, symbol.handle, bytes)
                })
                .collect();
            if !requests.is_empty() {
                self.client.device(self.target).read_multi(&mut requests)?;
            }
            let mut replies = Vec::with_capacity(requests.len());
            for req in &requests {
                match req.data() {
                    Ok(data) => replies.push(Ok(data.to_vec())),
                    Err(error) if is_stale(&error) => return Err(error.into()),
                    Err(error) => replies.push(Err(TagReadError(error.to_string()))),
                }
            }
            let mut replies = replies.into_iter();
            for entry in points {
                let reading = match entry {
                    Err(error) => Err(error),
                    Ok((_, kind, _)) => replies
                        .next()
                        .expect("每个 ADS Sum Read 请求对应一个响应")
                        .and_then(|data| {
                            Value::decode_scalar(kind, &data, ByteOrder::LittleEndian)
                                .map(|value| Reading {
                                    value,
                                    quality: Quality::Good,
                                    source_timestamp: None,
                                })
                                .map_err(|error| TagReadError(format!("{error:#}")))
                        }),
                };
                output.push(reading);
            }
        }
        Ok(output)
    }

    fn write(&mut self, name: &str, value: Value) -> Result<()> {
        let symbol = self
            .symbol(name)
            .map_err(|error| WriteRejected(format!("写入前无法解析符号：{error:#}")))?;
        symbol
            .validate(value.data_type())
            .map_err(|error| WriteRejected(format!("{error:#}")))?;
        if symbol.read_only {
            return Err(WriteRejected("PLC 符号为只读".into()).into());
        }
        let bytes = value
            .encode_scalar(ByteOrder::LittleEndian)
            .map_err(|error| WriteRejected(format!("{error:#}")))?;
        match self.client.device(self.target).write(
            index::RW_SYMVAL_BYHANDLE,
            symbol.handle,
            &bytes,
        ) {
            Err(error @ ads::Error::Ads(_, _, _)) if !is_stale(&error) && !is_ambiguous(&error) => {
                Err(WriteRejected(error.to_string()).into())
            }
            result => Ok(result?),
        }
    }

    fn release_handles(&mut self) {
        let handles: Vec<_> = self
            .symbols
            .values()
            .map(|symbol| symbol.handle.to_le_bytes())
            .collect();
        for group in handles.chunks(SUM_LIMIT) {
            let mut requests: Vec<_> = group
                .iter()
                .map(|bytes| WriteRequest::new(index::RELEASE_SYMHANDLE, 0, bytes))
                .collect();
            // A lost connection cannot acknowledge releases. Close it promptly on the first failure.
            if self
                .client
                .device(self.target)
                .write_multi(&mut requests)
                .is_err()
            {
                break;
            }
        }
    }
}

fn field(entry: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(
        entry[offset..offset + 4]
            .try_into()
            .expect("固定长度 ADS 字段"),
    )
}

fn is_transport_error(error: &anyhow::Error) -> bool {
    match error.downcast_ref::<ads::Error>() {
        Some(error) => {
            !matches!(error, ads::Error::Ads(_, _, _)) || is_stale(error) || is_ambiguous(error)
        }
        None => false,
    }
}

fn is_stale(error: &ads::Error) -> bool {
    matches!(error, ads::Error::Ads(_, _, 0x711 | 0x722))
}

fn is_ambiguous(error: &ads::Error) -> bool {
    matches!(
        error,
        ads::Error::Ads(
            _,
            _,
            0x06 | 0x07 | 0x0d | 0x12 | 0x15 | 0x1b | 0x719 | 0x745
        )
    )
}
