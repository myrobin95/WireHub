use super::{Live, addresses, read_value};
use anyhow::{Result, ensure};
use opcua::{
    client::DataChangeCallback,
    types::{
        DataChangeFilter, DataChangeTrigger, DeadbandType, ExtensionObject,
        MonitoredItemCreateRequest, MonitoringMode, MonitoringParameters, StatusCode,
        TimestampsToReturn,
    },
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{Notify, mpsc},
    task::JoinHandle,
};
use wirehub_core::{DataType, Device, TagRead};

const LIMIT: usize = 64;

pub(super) struct Pump(JoinHandle<()>);

impl Drop for Pump {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) async fn subscribe(
    live: &Live,
    device: &Device,
    deadband: f64,
    updates: mpsc::Sender<(String, TagRead)>,
) -> Result<(Vec<String>, Option<Pump>)> {
    let mut points = Vec::new();
    let mut unfiltered = Vec::new();
    let mut filtered = Vec::new();
    for tag in device.tags().take(LIMIT) {
        let Ok(node) = addresses::resolve(tag, &live.namespaces) else {
            continue;
        };
        points.push((tag.id.clone(), tag.data_type));
        // The UA Server compares raw values before WireHub applies engineering scaling.
        let filter = absolute_deadband_filter(tag.data_type, deadband);
        let requests = if filter.is_null() {
            &mut unfiltered
        } else {
            &mut filtered
        };
        requests.push(MonitoredItemCreateRequest {
            item_to_monitor: node.into(),
            monitoring_mode: MonitoringMode::Reporting,
            requested_parameters: MonitoringParameters {
                client_handle: points.len() as u32,
                sampling_interval: tag.scan_ms.unwrap_or(device.scan_ms).max(50) as f64,
                filter,
                queue_size: 1,
                discard_oldest: true,
            },
        });
    }
    if points.is_empty() {
        return Ok((Vec::new(), None));
    }

    let pending = Arc::new(Mutex::new(BTreeMap::new()));
    let ready = Arc::new(Notify::new());
    let callback = {
        let pending = pending.clone();
        let ready = ready.clone();
        let points = points.clone();
        DataChangeCallback::new(move |sample, item| {
            if let Some((id, kind)) = item
                .client_handle()
                .checked_sub(1)
                .and_then(|index| points.get(index as usize))
            {
                // Each registered handle owns at most one pending value. Keep replacing it
                // while the engine waits for a read or write rather than queuing every change.
                pending
                    .lock()
                    .expect("OPC UA pending subscription updates")
                    .insert(id.clone(), read_value(sample, *kind));
                ready.notify_one();
            }
        })
    };
    let sub = live
        .session
        .create_subscription(Duration::from_millis(100), 60, 10, 0, 0, true, callback)
        .await;
    let id = match sub {
        Ok(id) => id,
        Err(error)
            if matches!(
                error.status(),
                StatusCode::BadServiceUnsupported | StatusCode::BadTooManySubscriptions
            ) =>
        {
            return Ok((Vec::new(), None));
        }
        Err(error) => return Err(error.into()),
    };
    let mut accepted = Vec::new();
    // If a server rejects the entire filtered request, its unfiltered items can still subscribe.
    for (requests, has_deadband) in [(unfiltered, false), (filtered, true)] {
        if requests.is_empty() {
            continue;
        }
        let requested_count = requests.len();
        let statuses = match live
            .session
            .create_monitored_items(id, TimestampsToReturn::Both, requests)
            .await
        {
            Ok(statuses) => statuses,
            Err(error) if monitor_falls_back_to_polling(error.status(), has_deadband) => {
                tracing::debug!(status = %error.status(), has_deadband, "OPC UA 监控项改用轮询");
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        ensure!(
            statuses.len() == requested_count,
            "OPC UA 监控项回执数量无效"
        );
        for status in statuses {
            let Some((tag_id, _)) = status
                .requested_parameters
                .client_handle
                .checked_sub(1)
                .and_then(|index| points.get(index as usize))
            else {
                anyhow::bail!("OPC UA 监控项回执标识无效");
            };
            if status.result.status_code.is_good() {
                accepted.push(tag_id.clone());
            } else {
                tracing::debug!(status = %status.result.status_code, has_deadband, "OPC UA 监控项改用轮询");
            }
        }
    }
    if accepted.is_empty() {
        live.session.delete_subscriptions(&[id]).await?;
        return Ok((Vec::new(), None));
    }

    let pump = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = updates.closed() => return,
                _ = ready.notified() => {}
            }
            let batch =
                std::mem::take(&mut *pending.lock().expect("OPC UA pending subscription updates"));
            for entry in batch {
                if updates.send(entry).await.is_err() {
                    return;
                }
            }
        }
    });
    Ok((accepted, Some(Pump(pump))))
}

fn absolute_deadband_filter(data_type: DataType, deadband: f64) -> ExtensionObject {
    let numeric = match data_type {
        DataType::Int16
        | DataType::UInt16
        | DataType::Int32
        | DataType::UInt32
        | DataType::Int64
        | DataType::UInt64
        | DataType::Float
        | DataType::Double => true,
        DataType::Bool | DataType::String | DataType::ByteArray => false,
    };
    if !numeric || deadband == 0. {
        return ExtensionObject::null();
    }
    ExtensionObject::from_message(DataChangeFilter {
        // A status change is always reported, independently of the numeric threshold.
        trigger: DataChangeTrigger::StatusValue,
        deadband_type: DeadbandType::Absolute as u32,
        deadband_value: deadband,
    })
}

fn monitor_falls_back_to_polling(status: StatusCode, has_deadband: bool) -> bool {
    matches!(
        status,
        StatusCode::BadServiceUnsupported | StatusCode::BadNotImplemented
    ) || has_deadband
        && matches!(
            status,
            StatusCode::BadFilterNotAllowed
                | StatusCode::BadMonitoredItemFilterInvalid
                | StatusCode::BadMonitoredItemFilterUnsupported
                | StatusCode::BadDeadbandFilterInvalid
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_deadband_is_only_sent_for_numeric_values() {
        let filter = absolute_deadband_filter(DataType::Int32, 1.25)
            .into_inner_as::<DataChangeFilter>()
            .unwrap();
        assert_eq!(filter.trigger, DataChangeTrigger::StatusValue);
        assert_eq!(filter.deadband_type, 1);
        assert_eq!(filter.deadband_value, 1.25);

        for kind in [DataType::Bool, DataType::String, DataType::ByteArray] {
            assert!(absolute_deadband_filter(kind, 1.25).is_null());
        }
        assert!(absolute_deadband_filter(DataType::Double, 0.).is_null());
    }

    #[test]
    fn service_filter_rejection_preserves_polling_without_hiding_transport_errors() {
        assert!(monitor_falls_back_to_polling(
            StatusCode::BadMonitoredItemFilterUnsupported,
            true
        ));
        assert!(!monitor_falls_back_to_polling(
            StatusCode::BadMonitoredItemFilterUnsupported,
            false
        ));
        assert!(!monitor_falls_back_to_polling(
            StatusCode::BadCommunicationError,
            true
        ));
    }
}
