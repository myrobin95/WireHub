use crate::{
    Access, BrowseEntry, Channel, Device, DeviceIoDiagnostics, DriverRegistry, DriverSession,
    IoEvent, IoOrigin, IoOutcome, Project, ProtocolDriver, Quality, Sample, StatusCode, Tag,
    TagRead, Value, WriteRejected,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::{
    runtime::Handle,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch},
    time::{Instant, sleep, sleep_until, timeout},
};

#[derive(Clone, Debug, Default)]
pub struct DeviceSnapshot {
    pub connected: bool,
    pub message: String,
    pub batches: u64,
    pub failures: u64,
    pub consecutive_failures: u32,
    /// Scheduled delay after the most recent failure. Cleared when the next attempt starts.
    pub retry_delay: Option<Duration>,
    pub last_good: Option<SystemTime>,
    generation: u64,
    session_has_good: bool,
    pub samples: BTreeMap<String, Sample>,
    pub io: DeviceIoDiagnostics,
}

/// A bounded write request occupies one slot in a device's command queue.
pub const MAX_WRITE_BATCH: usize = 32;

/// One latest-value channel per device. A slow UI skips intermediate frames without losing current tag values.
pub struct Acquisition {
    devices: BTreeMap<String, DeviceControl>,
    workers: BTreeMap<String, DeviceWorker>,
}

struct DeviceWorker {
    // Dropping the owner signals the worker to disconnect, even if read/write handles remain.
    _stop: watch::Sender<()>,
    updates: watch::Sender<DeviceSnapshot>,
}

#[derive(Clone)]
struct DeviceControl {
    view: watch::Receiver<DeviceSnapshot>,
    commands: mpsc::Sender<DeviceCommand>,
    timeout: Duration,
    refresh_slot: Arc<Semaphore>,
}

enum DeviceCommand {
    Write(WriteCommand),
    WriteBatch {
        entries: Vec<(String, Value)>,
        generation: u64,
        expires: Instant,
        completed: oneshot::Sender<Vec<WriteOutcome>>,
    },
    Browse {
        generation: u64,
        completed: oneshot::Sender<Result<Vec<BrowseEntry>>>,
    },
    Refresh {
        generation: u64,
        expires: Instant,
        permit: OwnedSemaphorePermit,
        completed: oneshot::Sender<Result<RefreshReport>>,
    },
}

/// Quality counts from the new reads in a completed refresh.
#[derive(Debug, Default)]
pub struct RefreshReport {
    pub requested: usize,
    pub good: usize,
    pub uncertain: usize,
    pub bad: usize,
}

impl RefreshReport {
    fn include(&mut self, chunk: Self) {
        self.requested += chunk.requested;
        self.good += chunk.good;
        self.uncertain += chunk.uncertain;
        self.bad += chunk.bad;
    }
}

struct WriteCommand {
    tag_id: String,
    value: Value,
    generation: u64,
    expires: Instant,
    completed: oneshot::Sender<WriteOutcome>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum WriteOutcome {
    Confirmed,
    Rejected(String),
    NotSent(String),
    InvalidValue(String),
    Unknown(String),
}

impl Acquisition {
    pub fn start(runtime: &Handle, project: &Project, registry: &DriverRegistry) -> Result<Self> {
        let mut engine = Self {
            devices: BTreeMap::new(),
            workers: BTreeMap::new(),
        };
        engine.attach_new_devices(runtime, project, registry)?;
        Ok(engine)
    }

    /// Reuse active sessions when the UI appends a device. Opening another project creates a new engine.
    pub fn attach_new_devices(
        &mut self,
        runtime: &Handle,
        project: &Project,
        registry: &DriverRegistry,
    ) -> Result<()> {
        project.validate(registry)?;
        for channel in &project.channels {
            let driver = registry.get(&channel.driver)?;
            let context = Arc::new(Channel {
                name: channel.name.clone(),
                driver: channel.driver.clone(),
                parameters: channel.parameters.clone(),
                timeout_ms: channel.timeout_ms,
                reconnect_ms: channel.reconnect_ms,
                offline_backoff: channel.offline_backoff,
                devices: Vec::new(),
            });
            for device in &channel.devices {
                if self.devices.contains_key(&device.id) {
                    continue;
                }
                let (updates, view) = watch::channel(DeviceSnapshot {
                    message: "等待首次采集".into(),
                    ..Default::default()
                });
                let (sender, commands) = mpsc::channel(32);
                let (lifetime, stop) = watch::channel(());
                self.workers.insert(
                    device.id.clone(),
                    DeviceWorker {
                        _stop: lifetime,
                        updates: updates.clone(),
                    },
                );
                self.devices.insert(
                    device.id.clone(),
                    DeviceControl {
                        view,
                        commands: sender,
                        timeout: Duration::from_millis(channel.timeout_ms),
                        refresh_slot: Arc::new(Semaphore::new(1)),
                    },
                );
                runtime.spawn(supervise(
                    driver.clone(),
                    context.clone(),
                    Arc::new(device.clone()),
                    updates,
                    commands,
                    stop,
                ));
            }
        }
        Ok(())
    }

    pub fn detach(&mut self, device_id: &str) {
        self.workers.remove(device_id);
        self.devices.remove(device_id);
    }

    /// Only copy a cache frame when a worker has published new values or changed connection state.
    pub fn changed_snapshot(&mut self, device_id: &str) -> Option<DeviceSnapshot> {
        let view = &mut self.devices.get_mut(device_id)?.view;
        if !view.has_changed().unwrap_or(false) {
            return None;
        }
        Some(view.borrow_and_update().clone())
    }

    pub fn is_connected(&self, device_id: &str) -> bool {
        self.devices
            .get(device_id)
            .is_some_and(|device| device.view.borrow().connected)
    }

    pub fn snapshot(&self, device_id: &str) -> Option<DeviceSnapshot> {
        self.devices
            .get(device_id)
            .map(|control| control.view.borrow().clone())
    }

    pub fn io_diagnostics(&self, device_id: &str) -> Option<DeviceIoDiagnostics> {
        self.devices
            .get(device_id)
            .map(DeviceControl::io_diagnostics)
    }

    /// Toggles the in-memory operation history. Counters continue when capture is paused.
    pub fn set_io_capture(&self, device_id: &str, enabled: bool) -> Result<()> {
        let worker = self.workers.get(device_id).context("设备未启动")?;
        worker
            .updates
            .send_modify(|snapshot| snapshot.io.capturing = enabled);
        Ok(())
    }

    /// Enables or pauses the separate wire-frame history for supported drivers.
    pub fn set_frame_capture(&self, device_id: &str, enabled: bool) -> Result<()> {
        let worker = self.workers.get(device_id).context("设备未启动")?;
        ensure!(
            worker.updates.borrow().io.frames_supported,
            "当前驱动未提供报文记录"
        );
        worker
            .updates
            .send_modify(|snapshot| snapshot.io.capturing_frames = enabled);
        Ok(())
    }

    /// Clears operation statistics and history while preserving the capture setting.
    pub fn reset_io_diagnostics(&self, device_id: &str) -> Result<()> {
        let worker = self.workers.get(device_id).context("设备未启动")?;
        worker.updates.send_modify(|snapshot| {
            let capturing = snapshot.io.capturing;
            let frames_supported = snapshot.io.frames_supported;
            let capturing_frames = snapshot.io.capturing_frames;
            snapshot.io = DeviceIoDiagnostics::default();
            snapshot.io.capturing = capturing;
            snapshot.io.frames_supported = frames_supported;
            snapshot.io.capturing_frames = capturing_frames;
        });
        Ok(())
    }
    pub fn browse(&self, device_id: &str) -> Result<oneshot::Receiver<Result<Vec<BrowseEntry>>>> {
        let control = self.devices.get(device_id).context("设备未启动")?;
        let snapshot = control.view.borrow();
        ensure!(snapshot.connected, "设备未连接");
        let (completed, reply) = oneshot::channel();
        control
            .commands
            .try_send(DeviceCommand::Browse {
                generation: snapshot.generation,
                completed,
            })
            .context("设备请求队列已满或已停止")?;
        Ok(reply)
    }

    /// Requests one full read of the connected device through its own serialized worker.
    pub fn refresh(&self, device_id: &str) -> Result<oneshot::Receiver<Result<RefreshReport>>> {
        let control = self.devices.get(device_id).context("设备未启动")?;
        let snapshot = control.view.borrow();
        ensure!(snapshot.connected, "设备未连接");
        let permit = control
            .refresh_slot
            .clone()
            .try_acquire_owned()
            .context("该设备已有刷新请求")?;
        let (completed, reply) = oneshot::channel();
        control
            .commands
            .try_send(DeviceCommand::Refresh {
                generation: snapshot.generation,
                expires: Instant::now() + control.timeout,
                permit,
                completed,
            })
            .context("设备请求队列已满或已停止")?;
        Ok(reply)
    }

    pub fn access(&self) -> AcquisitionAccess {
        AcquisitionAccess {
            devices: self.devices.clone(),
        }
    }

    pub fn write(
        &self,
        device_id: &str,
        tag_id: &str,
        value: Value,
    ) -> Result<oneshot::Receiver<WriteOutcome>> {
        self.devices
            .get(device_id)
            .context("设备未启动")?
            .enqueue(tag_id, value)
    }
}

/// Read and write capabilities without ownership of the device tasks.
/// An OPC UA endpoint can keep last samples after collection stops without keeping workers alive.
#[derive(Clone, Default)]
pub struct AcquisitionAccess {
    devices: BTreeMap<String, DeviceControl>,
}

impl AcquisitionAccess {
    pub fn sample(&self, device_id: &str, tag_id: &str) -> Option<Sample> {
        self.devices
            .get(device_id)?
            .view
            .borrow()
            .samples
            .get(tag_id)
            .cloned()
    }

    pub fn io_diagnostics(&self, device_id: &str) -> Option<DeviceIoDiagnostics> {
        self.devices
            .get(device_id)
            .map(DeviceControl::io_diagnostics)
    }

    pub fn write(
        &self,
        device_id: &str,
        tag_id: &str,
        value: Value,
    ) -> Result<oneshot::Receiver<WriteOutcome>> {
        self.devices
            .get(device_id)
            .context("设备未启动")?
            .enqueue(tag_id, value)
    }

    /// Enqueues an ordered write batch for a single device, with one result per item.
    pub fn write_batch(
        &self,
        device_id: &str,
        entries: Vec<(String, Value)>,
    ) -> Result<oneshot::Receiver<Vec<WriteOutcome>>> {
        let control = self.devices.get(device_id).context("设备未启动")?;
        let snapshot = control.view.borrow();
        ensure!(snapshot.connected, "设备未连接");
        ensure!(
            (1..=MAX_WRITE_BATCH).contains(&entries.len()),
            "每批写入需要 1 到 {MAX_WRITE_BATCH} 个点"
        );
        let (completed, outcome) = oneshot::channel();
        control
            .commands
            .try_send(DeviceCommand::WriteBatch {
                entries,
                generation: snapshot.generation,
                expires: Instant::now() + control.timeout,
                completed,
            })
            .context("设备写入队列已满或已停止")?;
        Ok(outcome)
    }
}

impl DeviceControl {
    fn io_diagnostics(&self) -> DeviceIoDiagnostics {
        self.view.borrow().io.clone()
    }

    /// Enqueue immediately or report unavailable. The owning device task supplies the outcome.
    fn enqueue(&self, tag_id: &str, value: Value) -> Result<oneshot::Receiver<WriteOutcome>> {
        let snapshot = self.view.borrow();
        ensure!(snapshot.connected, "设备未连接");
        let (completed, outcome) = oneshot::channel();
        self.commands
            .try_send(DeviceCommand::Write(WriteCommand {
                tag_id: tag_id.to_owned(),
                value,
                generation: snapshot.generation,
                expires: Instant::now() + self.timeout,
                completed,
            }))
            .context("设备写入队列已满或已停止")?;
        Ok(outcome)
    }
}

async fn supervise(
    driver: Arc<dyn ProtocolDriver>,
    channel: Arc<Channel>,
    device: Arc<Device>,
    updates: watch::Sender<DeviceSnapshot>,
    commands: mpsc::Receiver<DeviceCommand>,
    mut stop: watch::Receiver<()>,
) {
    let commands = Arc::new(tokio::sync::Mutex::new(commands));
    loop {
        if stop.has_changed().is_err() {
            return;
        }
        updates.send_if_modified(|snapshot| snapshot.retry_delay.take().is_some());
        let attempt = tokio::spawn(run_session(
            driver.clone(),
            channel.clone(),
            device.clone(),
            updates.clone(),
            commands.clone(),
            stop.clone(),
        ));
        let failure = match attempt.await {
            Ok(Ok(())) => return,
            Ok(Err(error)) => format!("{error:#}"),
            Err(error) => format!("驱动任务异常：{error}"),
        };
        tracing::warn!(device = %device.id, %failure, "设备采集中断");
        let mut retry_delay = Duration::from_millis(channel.reconnect_ms);
        updates.send_modify(|snapshot| {
            snapshot.connected = false;
            snapshot.failures = snapshot.failures.saturating_add(1);
            snapshot.consecutive_failures = snapshot.consecutive_failures.saturating_add(1);
            retry_delay =
                Duration::from_millis(channel.reconnect_delay_ms(snapshot.consecutive_failures));
            snapshot.retry_delay = Some(retry_delay);
            snapshot.message = failure.clone();
            for tag in device.tags() {
                let sample = snapshot
                    .samples
                    .entry(tag.id.clone())
                    .or_insert_with(|| Sample {
                        value: None,
                        raw_value: None,
                        source_timestamp: None,
                        server_timestamp: SystemTime::now(),
                        quality: Quality::Bad,
                        status: StatusCode::CommunicationError,
                        diagnostic: None,
                    });
                sample.quality = Quality::Bad;
                sample.status = StatusCode::CommunicationError;
                sample.diagnostic = Some(failure.clone());
                sample.server_timestamp = SystemTime::now();
            }
        });
        // A request queued for a failed connection must receive a result even when no
        // replacement connection can ever be established.
        {
            let mut commands = commands.lock().await;
            while let Ok(command) = commands.try_recv() {
                match command {
                    DeviceCommand::Write(command) => {
                        let _ = command
                            .completed
                            .send(WriteOutcome::NotSent("设备会话已中断".into()));
                    }
                    DeviceCommand::WriteBatch {
                        entries, completed, ..
                    } => {
                        let _ = completed.send(
                            entries
                                .iter()
                                .map(|_| WriteOutcome::NotSent("设备会话已中断".into()))
                                .collect(),
                        );
                    }
                    DeviceCommand::Browse { completed, .. } => {
                        let _ = completed.send(Err(anyhow::anyhow!("设备会话已中断")));
                    }
                    DeviceCommand::Refresh { completed, .. } => {
                        let _ = completed.send(Err(anyhow::anyhow!("设备会话已中断")));
                    }
                }
            }
        }
        tokio::select! {
            _ = stop.changed() => return,
            _ = sleep(retry_delay) => {}
        }
    }
}

async fn run_session(
    driver: Arc<dyn ProtocolDriver>,
    channel: Arc<Channel>,
    device: Arc<Device>,
    updates: watch::Sender<DeviceSnapshot>,
    commands: Arc<tokio::sync::Mutex<mpsc::Receiver<DeviceCommand>>>,
    mut stop: watch::Receiver<()>,
) -> Result<()> {
    let limit = Duration::from_millis(channel.timeout_ms);
    let mut session = driver.session(&channel, &device);
    let frame_updates = updates.clone();
    let frames_supported = session.set_frame_observer(Arc::new(move |direction, bytes| {
        frame_updates.send_if_modified(|snapshot| {
            if snapshot.io.capturing_frames {
                snapshot.io.record_frame(direction, bytes);
                true
            } else {
                false
            }
        });
    }));
    updates.send_if_modified(|snapshot| {
        let changed = snapshot.io.frames_supported != frames_supported;
        snapshot.io.frames_supported = frames_supported;
        changed
    });
    let work = async {
        timeout(limit, session.connect())
            .await
            .context("连接超时")??;
        ensure!(session.connected(), "驱动连接未就绪");
        tracing::info!(device = %device.id, "设备已连接");
        updates.send_modify(|snapshot| {
            snapshot.connected = true;
            snapshot.generation = snapshot.generation.wrapping_add(1);
            snapshot.session_has_good = false;
            snapshot.message = if device.scan_mode.is_periodic() {
                session.diagnostics()
            } else {
                "已连接，等待手动刷新".to_owned()
            };
        });
        let mut commands = commands.lock().await;
        poll_device(session.as_mut(), &device, limit, &updates, &mut commands).await
    };
    let outcome = tokio::select! {
        biased;
        _ = stop.changed() => Ok(()),
        outcome = work => outcome,
    };
    // A failed driver must also release its resources before the next connection attempt.
    if !matches!(timeout(limit, session.disconnect()).await, Ok(Ok(()))) {
        tracing::warn!(device = %device.id, "断开连接失败或超时");
    }
    outcome
}

struct ScanGroup<'a> {
    tags: Vec<&'a Tag>,
    next: Instant,
    period: Duration,
}

struct ScanContext<'a> {
    tags_by_id: BTreeMap<&'a str, &'a Tag>,
    subscribed: BTreeSet<String>,
    updates: &'a watch::Sender<DeviceSnapshot>,
    max_batch_size: usize,
    limit: Duration,
    generation: u64,
}

async fn poll_device(
    session: &mut dyn DriverSession,
    device: &Device,
    limit: Duration,
    updates: &watch::Sender<DeviceSnapshot>,
    commands: &mut mpsc::Receiver<DeviceCommand>,
) -> Result<()> {
    const SUBSCRIPTION_QUEUE: usize = 128;
    const RECONCILE_MS: u64 = 2_000;
    let (push, mut notifications) = mpsc::channel::<(String, TagRead)>(SUBSCRIPTION_QUEUE);
    // A subscription can deliver an initial value even when periodic scans are disabled.
    let subscribed: BTreeSet<_> = if device.scan_mode.is_periodic() {
        timeout(limit, session.subscribe(device, push))
            .await
            .context("注册设备订阅超时")??
            .into_iter()
            .collect()
    } else {
        BTreeSet::new()
    };
    let mut groups = BTreeMap::new();
    let mut tags_by_id = BTreeMap::new();
    for tag in device.tags() {
        tags_by_id.insert(tag.id.as_str(), tag);
        if !device.scan_mode.is_periodic() {
            continue;
        }
        let ms = tag.scan_ms.unwrap_or(device.scan_ms);
        // A periodic read provides a baseline and detects silent subscriptions or offline devices.
        let ms = if subscribed.contains(&tag.id) {
            ms.max(RECONCILE_MS)
        } else {
            ms
        };
        let group = groups.entry(ms).or_insert_with(|| ScanGroup {
            tags: Vec::new(),
            next: Instant::now(),
            period: Duration::from_millis(ms),
        });
        group.tags.push(tag);
    }
    let scan_context = ScanContext {
        tags_by_id,
        subscribed,
        updates,
        max_batch_size: session.max_batch_size().max(1),
        limit,
        generation: updates.borrow().generation,
    };
    let mut health = tokio::time::interval(Duration::from_secs(1));
    health.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let next = groups.values_mut().min_by_key(|group| group.next);
        let scan = async {
            match next {
                Some(group) => {
                    sleep_until(group.next).await;
                    group
                }
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = health.tick() => ensure!(session.connected(), "设备会话已断开"),
            group = scan => {
                for tags in group.tags.chunks(scan_context.max_batch_size) {
                    scan_context.read_chunk(session, tags, IoOrigin::Periodic).await?;
                    // Admit at most one queued command between chunks to keep both paths moving.
                    if let Ok(command) = commands.try_recv() {
                        execute_command(session, &scan_context, command).await?;
                    }
                }
                scan_context.finish_scan(session);
                // Missed scans are skipped so a recovered device never receives a burst of old requests.
                group.next = Instant::now() + group.period;
            }
            notification = notifications.recv(), if !scan_context.subscribed.is_empty() => {
                let (tag_id, reading) = notification.context("设备订阅已中断")?;
                if scan_context.subscribed.contains(&tag_id)
                    && let Some(tag) = scan_context.tags_by_id.get(tag_id.as_str())
                {
                    let now = SystemTime::now();
                    updates.send_modify(|snapshot| {
                        snapshot.io.notification_points =
                            snapshot.io.notification_points.saturating_add(1);
                        snapshot.consecutive_failures = 0;
                        if update_sample(snapshot, tag, reading, now) == Quality::Good {
                            snapshot.message = session.diagnostics();
                        }
                    });
                }
            }
            command = commands.recv() => {
                let Some(command) = command else { return Ok(()); };
                execute_command(session, &scan_context, command).await?;
            }
        }
    }
}

impl ScanContext<'_> {
    async fn read_chunk(
        &self,
        session: &mut dyn DriverSession,
        tags: &[&Tag],
        origin: IoOrigin,
    ) -> Result<RefreshReport> {
        let started = Instant::now();
        let readings = match timeout(self.limit, session.read_batch(tags)).await {
            Ok(Ok(readings)) if readings.len() == tags.len() => Ok(readings),
            Ok(Ok(_)) => Err((
                IoOutcome::InvalidReply,
                anyhow::anyhow!("返回点数与请求不一致"),
            )),
            Ok(Err(error)) => Err((IoOutcome::Failed, error)),
            Err(error) => Err((
                IoOutcome::TimedOut,
                anyhow::Error::new(error).context("批量读取超时"),
            )),
        };
        let elapsed = started.elapsed();
        let readings = match readings {
            Ok(readings) => readings,
            Err((outcome, error)) => {
                self.updates.send_modify(|snapshot| {
                    snapshot
                        .io
                        .record(IoEvent::new(origin, outcome, tags.len(), elapsed));
                });
                return Err(error);
            }
        };
        let event = IoEvent::new(origin, IoOutcome::Completed, tags.len(), elapsed);
        let mut report = RefreshReport {
            requested: tags.len(),
            ..Default::default()
        };
        self.updates.send_modify(|snapshot| {
            // Even a point-level rejection proves that the transport has recovered.
            snapshot.consecutive_failures = 0;
            for (tag, reading) in tags.iter().zip(readings) {
                let reading = reading.map(|mut reading| {
                    // Reconciliation reads without a source time preserve the time of an
                    // identical Good subscription value.
                    if reading.source_timestamp.is_none()
                        && self.subscribed.contains(&tag.id)
                        && let Some(previous) = snapshot.samples.get(&tag.id)
                        && previous.quality == Quality::Good
                        && reading.quality == Quality::Good
                        && previous.raw_value.as_ref().or(previous.value.as_ref())
                            == Some(&reading.value)
                    {
                        reading.source_timestamp = previous.source_timestamp;
                    }
                    reading
                });
                match update_sample(snapshot, tag, reading, event.finished_at) {
                    Quality::Good => report.good += 1,
                    Quality::Uncertain => report.uncertain += 1,
                    Quality::Bad => report.bad += 1,
                }
            }
            snapshot.io.read_good_points = snapshot
                .io
                .read_good_points
                .saturating_add(report.good as u64);
            snapshot.io.read_uncertain_points = snapshot
                .io
                .read_uncertain_points
                .saturating_add(report.uncertain as u64);
            snapshot.io.read_bad_points = snapshot
                .io
                .read_bad_points
                .saturating_add(report.bad as u64);
            snapshot.io.record(event);
        });
        Ok(report)
    }

    fn finish_scan(&self, session: &dyn DriverSession) {
        self.updates.send_modify(|snapshot| {
            snapshot.batches = snapshot.batches.saturating_add(1);
            snapshot.message = if snapshot.session_has_good {
                session.diagnostics()
            } else {
                "已连接，等待首个有效读数（检查 Tag 诊断）".to_owned()
            };
        });
    }
}

fn update_sample(
    snapshot: &mut DeviceSnapshot,
    tag: &Tag,
    reading: TagRead,
    received: SystemTime,
) -> Quality {
    let (status, diagnostic) = match reading {
        Ok(reading) if tag.data_type == reading.value.data_type() => {
            let values = match tag.scaling {
                Some(scaling) => scaling
                    .engineering_value(&reading.value)
                    .map(|engineering| (engineering, Some(reading.value))),
                None => Ok((reading.value, None)),
            };
            match values {
                Ok((value, raw_value)) => {
                    if reading.quality == Quality::Good {
                        snapshot.last_good = Some(received);
                        snapshot.session_has_good = true;
                    }
                    snapshot.samples.insert(
                        tag.id.clone(),
                        Sample {
                            value: Some(value),
                            raw_value,
                            quality: reading.quality,
                            status: StatusCode::Ok,
                            source_timestamp: reading.source_timestamp,
                            server_timestamp: received,
                            diagnostic: None,
                        },
                    );
                    return reading.quality;
                }
                Err(error) => (
                    StatusCode::InvalidData,
                    format!("工程量换算失败：{error:#}"),
                ),
            }
        }
        Ok(_) => (
            StatusCode::InvalidData,
            "返回的数据类型与配置不一致".to_owned(),
        ),
        Err(error) => (StatusCode::DeviceError, error.0),
    };
    let (source_timestamp, value, raw_value) = snapshot
        .samples
        .remove(&tag.id)
        .map(|sample| (sample.source_timestamp, sample.value, sample.raw_value))
        .unwrap_or_default();
    snapshot.samples.insert(
        tag.id.clone(),
        Sample {
            quality: Quality::Bad,
            status,
            diagnostic: Some(diagnostic),
            server_timestamp: received,
            source_timestamp,
            value,
            raw_value,
        },
    );
    Quality::Bad
}

async fn execute_command(
    session: &mut dyn DriverSession,
    scan: &ScanContext<'_>,
    command: DeviceCommand,
) -> Result<()> {
    let tags = &scan.tags_by_id;
    let generation = scan.generation;
    let limit = scan.limit;
    match command {
        DeviceCommand::Write(command) => execute_write(session, scan, command).await,
        DeviceCommand::WriteBatch {
            entries,
            generation: origin,
            expires,
            completed,
        } => {
            if completed.is_closed() {
                return Ok(());
            }
            let started = Instant::now();
            let mut failure = None;
            let mut outcomes = Vec::with_capacity(entries.len());
            for (tag, value) in entries {
                let remaining = (started + limit).saturating_duration_since(Instant::now());
                let outcome = if failure.is_some() || completed.is_closed() {
                    WriteOutcome::NotSent("设备会话已中断或操作已取消".into())
                } else if origin != generation || started >= expires || remaining.is_zero() {
                    WriteOutcome::NotSent("设备会话已更换或批量写入已超时".into())
                } else {
                    perform_write(
                        session,
                        tags.get(tag.as_str()).copied(),
                        value,
                        remaining,
                        scan.updates,
                        IoOrigin::BatchWrite,
                    )
                    .await
                };
                if let WriteOutcome::Unknown(reason) = &outcome {
                    failure = Some(reason.clone());
                }
                outcomes.push(outcome);
            }
            let _ = completed.send(outcomes);
            if let Some(reason) = failure {
                anyhow::bail!("{reason}");
            }
            Ok(())
        }
        DeviceCommand::Browse {
            generation: requested,
            completed,
        } => {
            if completed.is_closed() {
                return Ok(());
            }
            if requested != generation {
                let _ = completed.send(Err(anyhow::anyhow!("设备会话已更换")));
                return Ok(());
            }
            match timeout(limit, session.browse_entries()).await {
                Ok(result) => {
                    let _ = completed.send(result);
                    Ok(())
                }
                Err(_) => {
                    let _ = completed.send(Err(anyhow::anyhow!("设备地址浏览超时")));
                    anyhow::bail!("设备地址浏览超时");
                }
            }
        }
        DeviceCommand::Refresh {
            generation: origin,
            expires,
            permit,
            completed,
        } => {
            if completed.is_closed() {
                return Ok(());
            }
            if origin != generation || Instant::now() >= expires {
                drop(permit);
                let _ = completed.send(Err(anyhow::anyhow!("设备会话已更换或刷新请求排队超时")));
                return Ok(());
            }
            let tags: Vec<_> = tags.values().copied().collect();
            let mut report = RefreshReport::default();
            for chunk in tags.chunks(scan.max_batch_size) {
                if completed.is_closed() {
                    return Ok(());
                }
                match scan.read_chunk(session, chunk, IoOrigin::Manual).await {
                    Ok(chunk) => report.include(chunk),
                    Err(error) => {
                        drop(permit);
                        let _ = completed.send(Err(anyhow::anyhow!("{error:#}")));
                        return Err(error);
                    }
                }
            }
            if !tags.is_empty() {
                scan.finish_scan(session);
            }
            drop(permit);
            let _ = completed.send(Ok(report));
            Ok(())
        }
    }
}

async fn execute_write(
    session: &mut dyn DriverSession,
    scan: &ScanContext<'_>,
    command: WriteCommand,
) -> Result<()> {
    let WriteCommand {
        tag_id,
        value,
        generation: origin,
        expires,
        completed,
    } = command;
    if origin != scan.generation || Instant::now() >= expires || completed.is_closed() {
        let _ = completed.send(WriteOutcome::NotSent(
            "会话已更换、请求已取消或排队超时".into(),
        ));
        return Ok(());
    }
    let outcome = perform_write(
        session,
        scan.tags_by_id.get(tag_id.as_str()).copied(),
        value,
        scan.limit,
        scan.updates,
        IoOrigin::SingleWrite,
    )
    .await;
    let lost = match &outcome {
        WriteOutcome::Unknown(reason) => Some(reason.clone()),
        _ => None,
    };
    let _ = completed.send(outcome);
    if let Some(reason) = lost {
        anyhow::bail!("{reason}");
    }
    Ok(())
}

async fn perform_write(
    session: &mut dyn DriverSession,
    tag: Option<&Tag>,
    value: Value,
    limit: Duration,
    updates: &watch::Sender<DeviceSnapshot>,
    origin: IoOrigin,
) -> WriteOutcome {
    let Some(tag) = tag else {
        return WriteOutcome::NotSent("找不到 Tag".into());
    };
    if tag.access != Access::ReadWrite
        || tag.published_data_type() != value.data_type()
        || !value.is_finite()
    {
        return WriteOutcome::NotSent("Tag 为只读或数值类型不匹配".into());
    }
    let raw_value = match tag.device_write_value(value) {
        Ok(raw) => raw,
        Err(error) => return WriteOutcome::InvalidValue(format!("{error:#}")),
    };
    let started = Instant::now();
    let (outcome, write_result) = match timeout(limit, session.write(tag, raw_value)).await {
        Ok(Ok(())) => (IoOutcome::Completed, WriteOutcome::Confirmed),
        Ok(Err(error)) if error.is::<WriteRejected>() => (
            IoOutcome::Rejected,
            WriteOutcome::Rejected(error.to_string()),
        ),
        Ok(Err(error)) => (
            IoOutcome::Failed,
            WriteOutcome::Unknown(format!("写请求通信异常：{error:#}")),
        ),
        Err(_) => (
            IoOutcome::TimedOut,
            WriteOutcome::Unknown("写请求应答超时，设备执行结果未知".into()),
        ),
    };
    let event = IoEvent::new(origin, outcome, 1, started.elapsed());
    updates.send_modify(|snapshot| {
        snapshot.io.record(event);
        if matches!(outcome, IoOutcome::Completed | IoOutcome::Rejected) {
            snapshot.consecutive_failures = 0;
        }
    });
    write_result
}
