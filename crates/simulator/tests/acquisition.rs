use anyhow::{Result, bail};
use async_trait::async_trait;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    runtime::Handle,
    time::{sleep, timeout},
};
use wirehub_core::*;
use wirehub_simulator::{POINTS, Simulator, add_device};

fn fixture() -> (Project, DriverRegistry) {
    let mut project = Project::empty("验收项目");
    add_device(&mut project);
    let mut registry = DriverRegistry::default();
    registry.register(Simulator).unwrap();
    (project, registry)
}

async fn wait_until(
    engine: &Acquisition,
    id: &str,
    condition: impl Fn(&DeviceSnapshot) -> bool,
) -> DeviceSnapshot {
    timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = engine.snapshot(id).unwrap();
            if condition(&snapshot) {
                return snapshot;
            }
            sleep(Duration::from_millis(3)).await;
        }
    })
    .await
    .expect("没有在期限内收到预期的设备状态")
}

#[test]
fn project_round_trip_and_failed_save_preserves_last_valid_file() -> Result<()> {
    let (mut project, registry) = fixture();
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("验收.wirehub.json");
    project.save(&path, &registry)?;
    add_device(&mut project);
    project.save(&path, &registry)?;
    let restored = Project::load(&path, &registry)?;
    assert_eq!(restored.channels[0].devices.len(), 2);
    assert_eq!(restored.channels[0].devices[1].tags().count(), 4);
    let original = std::fs::read(&path)?;
    project.channels[0].devices[0].groups[0].tags[0].data_type = DataType::String;
    assert!(project.save(&path, &registry).is_err());
    assert_eq!(std::fs::read(&path)?, original);
    project.format_version = 99;
    assert!(project.validate(&registry).is_err());
    Ok(())
}

#[tokio::test]
async fn different_scan_rates_and_adding_device_preserve_running_session() -> Result<()> {
    let (mut project, registry) = fixture();
    let device = &mut project.channels[0].devices[0];
    device.scan_ms = 20;
    device.groups[0].tags[0].scan_ms = Some(1000);
    let mut engine = Acquisition::start(&Handle::current(), &project, &registry)?;
    let first = wait_until(&engine, "sim-001", |s| s.samples.len() == 4).await;
    add_device(&mut project);
    engine.attach_new_devices(&Handle::current(), &project, &registry)?;
    let next = wait_until(&engine, "sim-001", |s| s.batches > first.batches + 2).await;
    assert_eq!(
        first.samples["sim-001.temperature"].source_timestamp,
        next.samples["sim-001.temperature"].source_timestamp
    );
    assert!(
        next.samples["sim-001.pressure"].source_timestamp
            > first.samples["sim-001.pressure"].source_timestamp
    );
    assert!(
        wait_until(&engine, "sim-002", |s| s.samples.len() == 4)
            .await
            .connected
    );
    Ok(())
}

#[tokio::test]
async fn demand_only_device_is_idle_until_refreshed() -> Result<()> {
    let (mut project, registry) = fixture();
    add_device(&mut project);
    for device in &mut project.channels[0].devices {
        device.scan_ms = 20;
    }
    project.channels[0].devices[0].scan_mode = ScanMode::DemandOnly;
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("demand.wirehub.json");
    project.save(&path, &registry)?;
    let project = Project::load(&path, &registry)?;
    assert_eq!(
        project.channels[0].devices[0].scan_mode,
        ScanMode::DemandOnly
    );
    assert_eq!(project.channels[0].devices[1].scan_mode, ScanMode::Periodic);

    let engine = Acquisition::start(&Handle::current(), &project, &registry)?;
    let _ = wait_until(&engine, "sim-001", |snapshot| snapshot.connected).await;
    let periodic = wait_until(&engine, "sim-002", |snapshot| snapshot.batches >= 3).await;
    assert!(engine.snapshot("sim-001").unwrap().samples.is_empty());

    let pending = engine.refresh("sim-001")?;
    assert!(engine.refresh("sim-001").is_err());
    let report = timeout(Duration::from_secs(1), pending).await???;
    assert_eq!(report.requested, 4);
    assert_eq!(report.good, 4);
    assert_eq!(report.bad, 0);
    let refreshed = engine.snapshot("sim-001").unwrap();
    assert_eq!(refreshed.batches, 1);
    assert_eq!(refreshed.samples.len(), 4);
    let _ = wait_until(&engine, "sim-002", |snapshot| {
        snapshot.batches >= periodic.batches + 3
    })
    .await;
    assert_eq!(engine.snapshot("sim-001").unwrap().batches, 1);
    let periodic_refresh = timeout(Duration::from_secs(1), engine.refresh("sim-002")?).await???;
    assert_eq!(periodic_refresh.good, 4);
    Ok(())
}

#[tokio::test]
async fn diagnostic_capture_is_optional_bounded_and_resettable() -> Result<()> {
    let (mut project, registry) = fixture();
    project.channels[0].devices[0].scan_mode = ScanMode::DemandOnly;
    let engine = Acquisition::start(&Handle::current(), &project, &registry)?;
    let _ = wait_until(&engine, "sim-001", |snapshot| snapshot.connected).await;
    engine.refresh("sim-001")?.await??;
    let before_capture = engine.snapshot("sim-001").unwrap();
    assert_eq!(before_capture.io.reads.completed, 1);
    assert!(before_capture.io.events().is_empty());

    engine.set_io_capture("sim-001", true)?;
    for _ in 0..(MAX_IO_EVENTS + 5) {
        engine.refresh("sim-001")?.await??;
    }
    let captured = engine.snapshot("sim-001").unwrap();
    assert_eq!(captured.io.reads.completed, MAX_IO_EVENTS as u64 + 6);
    assert_eq!(captured.io.events().len(), MAX_IO_EVENTS);
    assert!(captured.io.events().iter().all(|event| {
        event.origin == IoOrigin::Manual && event.outcome == IoOutcome::Completed
    }));

    engine.set_io_capture("sim-001", false)?;
    engine.refresh("sim-001")?.await??;
    let paused = engine.snapshot("sim-001").unwrap();
    assert_eq!(paused.io.events(), captured.io.events());
    assert_eq!(paused.io.reads.completed, captured.io.reads.completed + 1);
    engine.reset_io_diagnostics("sim-001")?;
    let reset = engine.snapshot("sim-001").unwrap();
    assert!(reset.io.events().is_empty());
    assert_eq!(reset.io.reads.completed, 0);
    assert_eq!(reset.samples.len(), 4);
    Ok(())
}

#[tokio::test]
async fn catalog_points_can_be_added_as_typed_read_only_tags() -> Result<()> {
    let (mut project, registry) = fixture();
    let device = &mut project.channels[0].devices[0];
    let mut aliases = Vec::new();
    for point in &POINTS {
        let alias = Tag::new(
            format!("{}（测试）", point.name),
            point.address.into(),
            point.data_type,
            Access::ReadOnly,
        );
        aliases.push((alias.id.clone(), point));
        device.put_tag("测试变量", alias);
    }
    let engine = Acquisition::start(&Handle::current(), &project, &registry)?;
    let snapshot = wait_until(&engine, "sim-001", |snapshot| snapshot.samples.len() == 8).await;
    for (id, point) in aliases {
        let added = &snapshot.samples[&id];
        let original = &snapshot.samples[&format!("sim-001.{}", point.address)];
        assert_eq!(added.quality, Quality::Good);
        assert_eq!(added.value, original.value);
        assert_eq!(
            added.value.as_ref().map(Value::data_type),
            Some(point.data_type)
        );
    }
    Ok(())
}

#[tokio::test]
async fn scaling_example_persists_and_exposes_both_temperature_values() -> Result<()> {
    let (_, registry) = fixture();
    let example =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/simulator-scaling.wirehub.json");
    let project = Project::load(&example, &registry)?;
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("scaled.wirehub.json");
    project.save(&path, &registry)?;
    let restored = Project::load(&path, &registry)?;
    let engine = Acquisition::start(&Handle::current(), &restored, &registry)?;
    let snapshot = wait_until(&engine, "sim-scale", |state| state.samples.len() == 2).await;
    let raw = &snapshot.samples["temperature-c"];
    let scaled = &snapshot.samples["temperature-f"];
    let (Some(Value::Double(celsius)), Some(Value::Double(fahrenheit))) =
        (&raw.value, &scaled.value)
    else {
        panic!("模拟温度应发布为 Double");
    };
    assert!((fahrenheit - celsius.mul_add(1.8, 32.)).abs() < 1e-9);
    assert_eq!(scaled.raw_value, raw.value);
    assert_eq!(scaled.source_timestamp, raw.source_timestamp);
    assert_eq!(scaled.quality, raw.quality);
    Ok(())
}

#[tokio::test]
async fn four_thousand_tags_remain_bounded_by_configured_tag_count() -> Result<()> {
    let (mut project, registry) = fixture();
    let device = &mut project.channels[0].devices[0];
    device.scan_ms = 20;
    let template = device.groups[0].tags[0].clone();
    device.groups[0].tags = (0..4096)
        .map(|index| Tag {
            id: format!("tag-{index}"),
            ..template.clone()
        })
        .collect();
    let engine = Acquisition::start(&Handle::current(), &project, &registry)?;
    let snapshot = wait_until(&engine, "sim-001", |s| s.batches >= 5).await;
    assert_eq!(snapshot.samples.len(), 4096);
    assert!(
        snapshot
            .samples
            .values()
            .all(|s| s.quality == Quality::Good)
    );
    Ok(())
}

#[tokio::test]
async fn simulator_rejects_writes_and_reads_after_disconnect() -> Result<()> {
    let (project, _) = fixture();
    let channel = &project.channels[0];
    let device = &channel.devices[0];
    let tag = device.tags().next().unwrap();
    let mut session = Simulator.session(channel, device);
    session.connect().await?;
    assert!(session.browse().await?.contains(&tag.address));
    assert!(session.write(tag, Value::Double(25.)).await.is_err());
    session.disconnect().await?;
    assert!(session.read_batch(&[tag]).await.is_err());
    Ok(())
}

// Only the first device experiences faults. Each reconnect advances to the next failure mode.
struct FaultDriver(Arc<AtomicUsize>);
struct FaultSession {
    inner: Box<dyn DriverSession>,
    attempt: usize,
}

impl ProtocolDriver for FaultDriver {
    fn info(&self) -> DriverInfo {
        DriverInfo {
            key: "fixture".into(),
            ..Simulator.info()
        }
    }
    fn validate(&self, channel: &Channel, device: &Device) -> Result<()> {
        Simulator.validate(channel, device)
    }
    fn session(&self, channel: &Channel, device: &Device) -> Box<dyn DriverSession> {
        let inner = Simulator.session(channel, device);
        if device.id == "sim-001" {
            Box::new(FaultSession {
                inner,
                attempt: self.0.fetch_add(1, Ordering::SeqCst),
            })
        } else {
            inner
        }
    }
}

#[async_trait]
impl DriverSession for FaultSession {
    async fn connect(&mut self) -> Result<()> {
        if self.attempt == 0 {
            bail!("模拟断线");
        }
        self.inner.connect().await
    }
    fn connected(&self) -> bool {
        self.inner.connected()
    }
    fn diagnostics(&self) -> String {
        self.inner.diagnostics()
    }
    async fn disconnect(&mut self) -> Result<()> {
        self.inner.disconnect().await
    }
    async fn browse(&mut self) -> Result<Vec<String>> {
        self.inner.browse().await
    }
    async fn read_batch(&mut self, tags: &[&Tag]) -> Result<Vec<TagRead>> {
        match self.attempt {
            1 => std::future::pending().await,
            2 => panic!("模拟驱动任务异常"),
            3 => Ok(Vec::new()),
            _ => self.inner.read_batch(tags).await,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disconnected_timed_out_panicked_and_short_reads_recover_independently() -> Result<()> {
    let (mut project, mut registry) = fixture();
    add_device(&mut project);
    let channel = &mut project.channels[0];
    channel.driver = "fixture".into();
    channel.timeout_ms = 30;
    channel.reconnect_ms = 100;
    channel.offline_backoff = Some(OfflineBackoff {
        after_failures: 2,
        max_delay_ms: 180,
    });
    for device in &mut channel.devices {
        device.scan_ms = 10;
    }
    let attempts = Arc::new(AtomicUsize::new(0));
    registry.register(FaultDriver(attempts.clone()))?;
    let engine = Acquisition::start(&Handle::current(), &project, &registry)?;
    for (index, (expected, delay_ms)) in [
        ("模拟断线", 100),
        ("超时", 180),
        ("驱动任务异常", 180),
        ("返回点数", 180),
    ]
    .into_iter()
    .enumerate()
    {
        let offline = wait_until(&engine, "sim-001", |s| s.message.contains(expected)).await;
        assert!(!offline.connected);
        assert!(offline.samples.values().all(|s| s.quality == Quality::Bad));
        assert_eq!(offline.consecutive_failures, index as u32 + 1);
        assert_eq!(offline.retry_delay, Some(Duration::from_millis(delay_ms)));
    }
    let recovered = wait_until(&engine, "sim-001", |s| s.batches >= 2).await;
    assert!(
        recovered
            .samples
            .values()
            .all(|s| s.quality == Quality::Good)
    );
    assert!(engine.snapshot("sim-002").unwrap().batches > recovered.batches);
    assert_eq!(recovered.consecutive_failures, 0);
    assert_eq!(recovered.retry_delay, None);
    assert_eq!(attempts.load(Ordering::SeqCst), 5);
    Ok(())
}
