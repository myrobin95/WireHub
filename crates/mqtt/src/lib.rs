//! MQTT telemetry publication for WireHub.

mod config;
mod payload;

pub use config::validate_config;
pub use wirehub_core::MqttConfig;

use anyhow::{Context, Result, ensure};
use rumqttc::{AsyncClient, Event, EventLoop, Incoming, MqttOptions, Outgoing, QoS};
use std::{fmt::Write, time::Duration};
use tokio::{
    runtime::Handle,
    sync::{oneshot, watch},
    task::{JoinHandle, yield_now},
    time::{self, MissedTickBehavior},
};
use wirehub_core::{AcquisitionAccess, DataType, Project};

const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT_SECONDS: u64 = 8;
const REQUEST_CAPACITY: usize = 1;
const MAX_INCOMING_PACKET_BYTES: usize = 16 * 1024;
const MAX_OUTGOING_PACKET_BYTES: usize = 256 * 1024;

/// Network state of a running publisher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MqttConnectionState {
    Connecting,
    Connected,
    Retrying,
}

/// Counters and connection status for the lifetime of this publisher.
#[derive(Clone, Debug)]
pub struct MqttStatus {
    pub state: MqttConnectionState,
    /// QoS 0 messages flushed to the socket. The broker does not acknowledge them.
    pub published_messages: u64,
    /// Samples that could not fit in the outgoing packet limit.
    pub skipped_messages: u64,
    pub last_error: Option<String>,
}

/// Owns the publisher task and closes the broker connection on drop.
pub struct MqttPublisher {
    task: JoinHandle<()>,
    status: watch::Receiver<MqttStatus>,
}

impl MqttPublisher {
    /// Start an enabled publisher for the given project and acquisition cache.
    /// Configuration, credential and topic errors are returned before connecting.
    pub fn start(
        runtime: &Handle,
        config: &MqttConfig,
        project: &Project,
        access: AcquisitionAccess,
    ) -> Result<Self> {
        ensure!(config.enabled, "项目未启用 MQTT 发布");
        let options = config::mqtt_options(config)?;
        let points = PublishPoint::from_project(project, &config.topic_prefix)?;
        let interval = Duration::from_millis(config.publish_interval_ms);
        let (updates, status) = watch::channel(MqttStatus {
            state: MqttConnectionState::Connecting,
            published_messages: 0,
            skipped_messages: 0,
            last_error: None,
        });
        let task = runtime.spawn(run_publisher(options, interval, points, access, updates));
        Ok(Self { task, status })
    }

    /// Read the latest connection and publishing status without blocking on network I/O.
    pub fn status(&self) -> MqttStatus {
        self.status.borrow().clone()
    }

    /// Cancel pending work and wait until the network connection has closed.
    pub async fn stop(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }
}

impl Drop for MqttPublisher {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct PublishPoint {
    device_id: String,
    tag_id: String,
    data_type: DataType,
    topic: String,
}

impl PublishPoint {
    fn from_project(project: &Project, prefix: &str) -> Result<Vec<Self>> {
        let mut points = Vec::new();
        for device in project.channels.iter().flat_map(|channel| &channel.devices) {
            ensure!(!device.id.is_empty(), "MQTT 发布要求设备 ID 非空");
            let device_level = topic_level(&device.id);
            for tag in device.tags() {
                ensure!(!tag.id.is_empty(), "MQTT 发布要求点位 ID 非空");
                let tag_level = topic_level(&tag.id);
                let topic = format!("{prefix}/{device_level}/{tag_level}");
                ensure!(topic.len() <= usize::from(u16::MAX), "MQTT 主题过长");
                points.push(Self {
                    device_id: device.id.clone(),
                    tag_id: tag.id.clone(),
                    data_type: tag.published_data_type(),
                    topic,
                });
            }
        }
        Ok(points)
    }
}

fn topic_level(id: &str) -> String {
    let mut level = String::with_capacity(id.len());
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            level.push(char::from(byte));
        } else {
            // Escape `%` as well, so IDs containing a literal escape stay distinct.
            let _ = write!(level, "%{byte:02X}");
        }
    }
    level
}

async fn run_publisher(
    options: MqttOptions,
    interval: Duration,
    points: Vec<PublishPoint>,
    access: AcquisitionAccess,
    updates: watch::Sender<MqttStatus>,
) {
    let mut retry_delay = INITIAL_RETRY_DELAY;
    loop {
        // A new client drops pending requests on disconnect. The next session reads the current cache.
        let (client, mut event_loop) = AsyncClient::new(options.clone(), REQUEST_CAPACITY);
        let mut network = event_loop.network_options();
        network.set_connection_timeout(CONNECT_TIMEOUT_SECONDS);
        event_loop.set_network_options(network);
        let (connected, wait_connected) = oneshot::channel();
        let connection = tokio::try_join!(
            drive_connection(event_loop, connected, &updates),
            publish_latest(client, wait_connected, interval, &points, &access, &updates)
        );
        if updates.borrow().state == MqttConnectionState::Connected {
            retry_delay = INITIAL_RETRY_DELAY;
        }
        updates.send_modify(|status| {
            status.state = MqttConnectionState::Retrying;
            status.last_error = connection.err().map(|error| format!("{error:#}"));
        });
        time::sleep(retry_delay).await;
        retry_delay = (retry_delay * 2).min(MAX_RETRY_DELAY);
        updates.send_modify(|status| status.state = MqttConnectionState::Connecting);
    }
}

async fn drive_connection(
    mut event_loop: EventLoop,
    connected: oneshot::Sender<()>,
    updates: &watch::Sender<MqttStatus>,
) -> Result<()> {
    let event = event_loop.poll().await.context("MQTT 连接失败")?;
    ensure!(
        matches!(event, Event::Incoming(Incoming::ConnAck(_))),
        "MQTT 连接未收到确认"
    );
    updates.send_modify(|status| {
        status.state = MqttConnectionState::Connected;
        status.last_error = None;
    });
    let _ = connected.send(());

    loop {
        let event = event_loop.poll().await.context("MQTT 连接中断")?;
        if matches!(event, Event::Outgoing(Outgoing::Publish(_))) {
            updates.send_modify(|status| {
                status.published_messages = status.published_messages.saturating_add(1);
            });
        }
    }
}

async fn publish_latest(
    client: AsyncClient,
    connected: oneshot::Receiver<()>,
    interval: Duration,
    points: &[PublishPoint],
    access: &AcquisitionAccess,
    updates: &watch::Sender<MqttStatus>,
) -> Result<()> {
    connected.await.context("MQTT 连接已关闭")?;
    let mut ticks = time::interval(interval);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        for (index, point) in points.iter().enumerate() {
            if index % 64 == 0 {
                // Empty cache entries never reach the channel; let the socket progress for large projects.
                yield_now().await;
            }
            let Some(sample) = access.sample(&point.device_id, &point.tag_id) else {
                continue;
            };
            // Reserve the fixed header, four remaining-length bytes and the topic length field.
            let payload_limit = MAX_OUTGOING_PACKET_BYTES - point.topic.len() - 7;
            let Some(payload) = payload::encode(point, &sample, payload_limit) else {
                updates.send_modify(|status| {
                    status.skipped_messages = status.skipped_messages.saturating_add(1);
                });
                continue;
            };
            client
                .publish(&point.topic, QoS::AtMostOnce, false, payload)
                .await
                .map_err(|_| anyhow::anyhow!("MQTT 发布通道已关闭"))?;
        }
    }
}
