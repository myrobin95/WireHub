use super::{Connection, is_transport_error};
use ads::{
    client::{AddNotifRequest, DelNotifRequest},
    index,
    notif::{Attributes, Handle, TransmissionMode},
};
use anyhow::{Result, ensure};
use std::{
    collections::BTreeMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use wirehub_core::{ByteOrder, DataType, Device, Quality, Reading, TagRead, Value};

const POINT_LIMIT: usize = 64;
const MAX_BACKLOG: usize = 256;
const DRAIN_INTERVAL: Duration = Duration::from_millis(10);

pub(super) struct Point {
    id: String,
    address: String,
    kind: DataType,
    cycle: Duration,
}

pub(super) fn select_tags(device: &Device) -> Vec<Point> {
    device
        .tags()
        .take(POINT_LIMIT)
        .map(|tag| Point {
            id: tag.id.clone(),
            address: tag.address.clone(),
            kind: tag.data_type,
            cycle: Duration::from_millis(tag.scan_ms.unwrap_or(device.scan_ms).max(20)),
        })
        .collect()
}

pub(super) struct NotificationPump {
    shutdown: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl NotificationPump {
    pub(super) async fn stop(self) {
        let _ = self.shutdown.send(());
        let _ = self.task.await;
    }
}

impl Connection {
    pub(super) fn register_notifications(
        &mut self,
        tags: Vec<Point>,
        updates: mpsc::Sender<(String, TagRead)>,
    ) -> Result<(Vec<String>, Option<NotificationPump>)> {
        let mut points = Vec::new();
        let mut requests = Vec::new();
        for tag in tags {
            let symbol = self.symbol(&tag.address).and_then(|symbol| {
                symbol.validate(tag.kind)?;
                Ok(symbol)
            });
            let symbol = match symbol {
                Ok(symbol) => symbol,
                Err(error) if is_transport_error(&error) => return Err(error),
                Err(_) => continue,
            };
            let attributes = Attributes::new(
                symbol.size,
                TransmissionMode::ServerOnChange,
                Duration::from_millis(50),
                tag.cycle,
            );
            requests.push(AddNotifRequest::new(
                index::RW_SYMVAL_BYHANDLE,
                symbol.handle,
                &attributes,
            ));
            points.push(tag);
        }
        if requests.is_empty() {
            return Ok((Vec::new(), None));
        }

        let device = self.client.device(self.target);
        if let Err(error) = device.add_notification_multi(&mut requests) {
            let error = anyhow::Error::from(error);
            if is_transport_error(&error) {
                return Err(error);
            }
            // Some runtimes reject the notification sum command. Keep polling those points.
            return Ok((Vec::new(), None));
        }

        let mut points_by_handle: BTreeMap<Handle, (String, DataType)> = BTreeMap::new();
        let mut accepted = Vec::new();
        for (request, tag) in requests.iter().zip(points) {
            if let Ok(handle) = request.handle()
                && handle != 0
            {
                self.notification_handles.push(handle);
                accepted.push(tag.id.clone());
                ensure!(
                    points_by_handle
                        .insert(handle, (tag.id, tag.kind))
                        .is_none(),
                    "ADS 返回重复的订阅句柄"
                );
            }
        }
        if accepted.is_empty() {
            return Ok((Vec::new(), None));
        }
        let receiver = self.client.get_notification_channel();
        let (shutdown, mut stop) = oneshot::channel();
        let task = tokio::task::spawn_blocking(move || {
            let mut pending = BTreeMap::new();
            // Drain the library receiver even while a synchronous ADS read is waiting.
            // If the engine falls behind, retain only the latest sample per registered point.
            while matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty))
                && !updates.is_closed()
            {
                if receiver.len() > MAX_BACKLOG {
                    // Dropping the sender triggers a reconnect and releases server handles.
                    return;
                }
                let notification = match receiver.recv_timeout(DRAIN_INTERVAL) {
                    Ok(notification) => Some(notification),
                    Err(error) if error.is_timeout() => None,
                    Err(_) => return,
                };
                if let Some(notification) = notification {
                    for sample in notification.samples() {
                        let Some((id, kind)) = points_by_handle.get(&sample.handle) else {
                            continue;
                        };
                        let Ok(value) =
                            Value::decode_scalar(*kind, sample.data, ByteOrder::LittleEndian)
                        else {
                            // TwinCAT reports invalid handles with a zero-length notification.
                            return;
                        };
                        pending.insert(
                            id.clone(),
                            Ok(Reading {
                                value,
                                quality: Quality::Good,
                                source_timestamp: filetime(sample.timestamp),
                            }),
                        );
                    }
                }
                while !pending.is_empty() {
                    let Ok(permit) = updates.try_reserve() else {
                        break;
                    };
                    let reading = pending.pop_first().expect("待发送的 ADS 点位");
                    permit.send(reading);
                }
            }
        });
        Ok((accepted, Some(NotificationPump { shutdown, task })))
    }

    pub(super) fn release_notifications(&mut self) {
        let mut requests: Vec<_> = self
            .notification_handles
            .drain(..)
            .map(DelNotifRequest::new)
            .collect();
        if !requests.is_empty() {
            let _ = self
                .client
                .device(self.target)
                .delete_notification_multi(&mut requests);
        }
    }
}

fn filetime(ticks: u64) -> Option<SystemTime> {
    // FILETIME counts 100 ns intervals since 1601-01-01 UTC. Zero means time was unavailable.
    const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
    if ticks == 0 {
        return None;
    }
    let delta = ticks.abs_diff(UNIX_EPOCH_TICKS);
    let elapsed = Duration::new(delta / 10_000_000, (delta % 10_000_000) as u32 * 100);
    if ticks < UNIX_EPOCH_TICKS {
        UNIX_EPOCH.checked_sub(elapsed)
    } else {
        UNIX_EPOCH.checked_add(elapsed)
    }
}
