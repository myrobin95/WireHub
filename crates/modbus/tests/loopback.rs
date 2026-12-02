use anyhow::Result;
use std::{
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::TcpListener,
    runtime::Handle,
    time::{sleep, timeout},
};
use tokio_modbus::{
    ExceptionCode, Request, Response,
    server::{Service, tcp::Server},
};
use wirehub_core::*;
use wirehub_modbus::ModbusTcp;

#[derive(Default)]
struct Bench {
    registers: [u16; 2],
    writes: usize,
    read_spans: Vec<(u16, u16)>,
}

struct Fixture(Arc<Mutex<Bench>>);

impl Service for Fixture {
    type Request = Request<'static>;
    type Response = Response;
    type Exception = ExceptionCode;
    type Future = Pin<Box<dyn Future<Output = Result<Response, ExceptionCode>> + Send>>;

    fn call(&self, request: Self::Request) -> Self::Future {
        let bench = self.0.clone();
        Box::pin(async move {
            if matches!(request, Request::WriteSingleRegister(0, 999)) {
                sleep(Duration::from_millis(600)).await;
            }
            let mut bench = bench.lock().unwrap();
            match request {
                Request::ReadHoldingRegisters(start, count) => {
                    bench.read_spans.push((start, count));
                    let range = usize::from(start)..usize::from(start) + usize::from(count);
                    let registers = bench
                        .registers
                        .get(range)
                        .ok_or(ExceptionCode::IllegalDataAddress)?;
                    Ok(Response::ReadHoldingRegisters(registers.to_vec()))
                }
                Request::WriteMultipleRegisters(0, words) if words.len() == 2 => {
                    bench.writes += 1;
                    bench.registers.copy_from_slice(&words);
                    Ok(Response::WriteMultipleRegisters(0, 2))
                }
                Request::WriteSingleRegister(0, 77) => Err(ExceptionCode::IllegalDataValue),
                Request::WriteSingleRegister(0, value) => {
                    bench.writes += 1;
                    bench.registers[0] = value;
                    Ok(Response::WriteSingleRegister(0, value))
                }
                _ => Err(ExceptionCode::IllegalFunction),
            }
        })
    }
}

fn tag(id: &str, address: &str, data_type: DataType, access: Access) -> Tag {
    Tag {
        id: id.into(),
        name: id.into(),
        address: address.into(),
        data_type,
        access,
        scan_ms: None,
        unit: String::new(),
        description: String::new(),
        scaling: None,
    }
}

fn project(address: SocketAddr) -> Project {
    let mut project = Project::empty("Modbus 回环");
    project.channels.push(Channel {
        name: "Modbus".into(),
        driver: "modbus-tcp".into(),
        parameters: Default::default(),
        timeout_ms: 250,
        reconnect_ms: 120,
        offline_backoff: None,
        devices: vec![Device {
            id: "mb".into(),
            name: "测试设备".into(),
            address: address.to_string(),
            scan_ms: 25,
            scan_mode: Default::default(),
            parameters: [("word_order".into(), "low_first".into())].into(),
            groups: vec![TagGroup {
                name: "测试点".into(),
                tags: vec![
                    tag("missing", "holding:2", DataType::UInt16, Access::ReadOnly),
                    tag("counter", "holding:0", DataType::UInt32, Access::ReadWrite),
                    tag("low", "holding:0", DataType::UInt16, Access::ReadWrite),
                ],
            }],
        }],
    });
    project
}

async fn wait_for(
    engine: &Acquisition,
    predicate: impl Fn(&DeviceSnapshot) -> bool,
) -> DeviceSnapshot {
    timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = engine.snapshot("mb").unwrap();
            if predicate(&snapshot) {
                return snapshot;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("等待 Modbus 结果超时")
}

#[tokio::test]
async fn field_round_trip_partial_exception_and_write_outcomes() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let project = project(listener.local_addr()?);
    let bench = Arc::new(Mutex::new(Bench {
        registers: [0x3344, 0x1122],
        ..Default::default()
    }));
    let service = bench.clone();
    let server = tokio::spawn(async move {
        Server::new(listener)
            .serve(
                &move |stream, _| {
                    let service = Fixture(service.clone());
                    async { Ok(Some((service, stream))) }
                },
                |_| {},
            )
            .await
    });
    let mut registry = DriverRegistry::default();
    registry.register(ModbusTcp)?;
    let engine = Acquisition::start(&Handle::current(), &project, &registry)?;
    let initial = wait_for(&engine, |s| s.samples.len() == 3).await;
    assert_eq!(
        initial.samples["counter"].value,
        Some(Value::UInt32(0x11223344))
    );
    assert_eq!(initial.samples["missing"].status, StatusCode::DeviceError);
    assert!(initial.connected);
    assert!(initial.io.reads.completed > 0);
    assert!(initial.io.read_bad_points > 0);
    assert!(initial.io.events().is_empty());
    engine.set_io_capture("mb", true)?;

    let read_only = engine.write("mb", "missing", Value::UInt16(1))?.await?;
    assert!(matches!(read_only, WriteOutcome::NotSent(_)));
    let write = engine
        .write("mb", "counter", Value::UInt32(0xABCD3456))?
        .await?;
    assert_eq!(write, WriteOutcome::Confirmed);
    wait_for(&engine, |s| {
        s.samples["counter"].value == Some(Value::UInt32(0xABCD3456))
    })
    .await;

    let rejected = engine.write("mb", "low", Value::UInt16(77))?.await?;
    assert!(matches!(rejected, WriteOutcome::Rejected(_)));
    let batch = engine
        .access()
        .write_batch(
            "mb",
            vec![
                ("missing".into(), Value::UInt16(1)),
                ("low".into(), Value::UInt16(77)),
                ("low".into(), Value::UInt16(999)),
                ("counter".into(), Value::UInt32(1)),
            ],
        )?
        .await?;
    assert!(matches!(
        batch.as_slice(),
        [
            WriteOutcome::NotSent(_),
            WriteOutcome::Rejected(_),
            WriteOutcome::Unknown(_),
            WriteOutcome::NotSent(_)
        ]
    ));
    let recovered = wait_for(&engine, |s| {
        s.failures > 0 && s.connected && s.samples["counter"].quality == Quality::Good
    })
    .await;
    assert_eq!(recovered.io.writes.completed, 1);
    assert_eq!(recovered.io.writes.rejected, 2);
    assert_eq!(recovered.io.writes.timeouts, 1);
    assert!(recovered.io.writes.last.is_some());
    assert!(
        recovered
            .io
            .events()
            .iter()
            .any(|event| { event.kind == IoKind::Write && event.outcome == IoOutcome::TimedOut })
    );
    {
        let bench = bench.lock().unwrap();
        assert_eq!(bench.writes, 1);
        assert_eq!(bench.registers, [0x3456, 0xABCD]);
        assert!(bench.read_spans.contains(&(0, 3)));
    }

    server.abort();
    let stopped = wait_for(&engine, |s| !s.connected && s.failures > 1).await;
    assert_eq!(stopped.samples["counter"].quality, Quality::Bad);
    assert_eq!(
        stopped.samples["counter"].value,
        Some(Value::UInt32(0xABCD3456))
    );
    Ok(())
}

#[test]
fn invalid_modbus_address_and_access_are_rejected() {
    let mut project = project("127.0.0.1:1502".parse().unwrap());
    let channel = &mut project.channels[0];
    channel.devices[0].groups[0].tags[1].address = "holding:65535".into();
    assert!(ModbusTcp.validate(channel, &channel.devices[0]).is_err());
    channel.devices[0].groups[0].tags[1].address = "input:0".into();
    assert!(ModbusTcp.validate(channel, &channel.devices[0]).is_err());
}

#[test]
fn rtu_validates_unit_id_serial_framing_and_registers() {
    let mut project = project("127.0.0.1:1502".parse().unwrap());
    let channel = &mut project.channels[0];
    channel.driver = "modbus-rtu".into();
    let device = &mut channel.devices[0];
    device.address = if cfg!(windows) {
        "com12"
    } else {
        "/dev/ttyUSB0"
    }
    .into();
    device.parameters.insert("unit_id".into(), 247.into());
    device.parameters.insert("baud_rate".into(), 19200.into());
    device.parameters.insert("parity".into(), "even".into());
    device.parameters.insert("stop_bits".into(), 1.into());
    let driver = wirehub_modbus::ModbusRtu::default();
    assert!(driver.validate(channel, &channel.devices[0]).is_ok());
    for bad_unit in [0, 248] {
        channel.devices[0]
            .parameters
            .insert("unit_id".into(), bad_unit.into());
        assert!(driver.validate(channel, &channel.devices[0]).is_err());
    }
    channel.devices[0]
        .parameters
        .insert("unit_id".into(), 1.into());
    channel.devices[0]
        .parameters
        .insert("parity".into(), "mark".into());
    assert!(driver.validate(channel, &channel.devices[0]).is_err());
}

#[test]
fn rtu_rejects_conflicting_settings_across_channels_on_same_port() -> Result<()> {
    let mut project = project("127.0.0.1:1502".parse()?);
    let channel = &mut project.channels[0];
    channel.driver = "modbus-rtu".into();
    channel.devices[0].address = if cfg!(windows) {
        "COM12"
    } else {
        "/dev/ttyUSB0"
    }
    .into();
    let mut other = channel.clone();
    other.devices[0].id.push_str("-other");
    if cfg!(windows) {
        other.devices[0].address = "com012".into();
    }
    for tag in &mut other.devices[0].groups[0].tags {
        tag.id.push_str("-other");
    }
    let mut registry = DriverRegistry::default();
    registry.register(wirehub_modbus::ModbusRtu::default())?;
    project.channels.push(other);
    project.validate(&registry)?;

    project.channels[1].devices[0]
        .parameters
        .insert("baud_rate".into(), 9600.into());
    let error = project.validate(&registry).unwrap_err();
    assert!(format!("{error:#}").contains("同一串口"));
    Ok(())
}

#[tokio::test]
async fn engineering_writes_reach_the_register_as_raw_values() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut project = project(listener.local_addr()?);
    let tag = &mut project.channels[0].devices[0].groups[0].tags[1];
    tag.scaling = Some(LinearScaling {
        method: ScalingMethod::Linear,
        output_type: DataType::Double,
        raw_low: 0.,
        raw_high: 1000.,
        engineering_low: 0.,
        engineering_high: 100.,
        clamp_low: true,
        clamp_high: true,
    });
    let bench = Arc::new(Mutex::new(Bench {
        registers: [250, 0],
        ..Default::default()
    }));
    let service = bench.clone();
    let server = tokio::spawn(async move {
        Server::new(listener)
            .serve(
                &move |stream, _| {
                    let service = Fixture(service.clone());
                    async { Ok(Some((service, stream))) }
                },
                |_| {},
            )
            .await
    });
    let mut drivers = DriverRegistry::default();
    drivers.register(ModbusTcp)?;
    let engine = Acquisition::start(&Handle::current(), &project, &drivers)?;
    let initial = wait_for(&engine, |snapshot| snapshot.samples.contains_key("counter")).await;
    assert_eq!(initial.samples["counter"].value, Some(Value::Double(25.)));
    assert_eq!(
        initial.samples["counter"].raw_value,
        Some(Value::UInt32(250))
    );

    assert!(matches!(
        engine.write("mb", "counter", Value::Double(101.))?.await?,
        WriteOutcome::InvalidValue(_)
    ));
    assert_eq!(bench.lock().unwrap().writes, 0);
    assert_eq!(
        engine.write("mb", "counter", Value::Double(73.06))?.await?,
        WriteOutcome::Confirmed
    );
    let updated = wait_for(&engine, |snapshot| {
        snapshot
            .samples
            .get("counter")
            .and_then(|sample| sample.raw_value.as_ref())
            == Some(&Value::UInt32(731))
    })
    .await;
    let Some(Value::Double(readback)) = updated.samples["counter"].value else {
        panic!("应返回 Double 工程值")
    };
    assert!((readback - 73.1).abs() < 1e-9);
    assert_eq!(updated.samples["low"].value, Some(Value::UInt16(731)));
    assert_eq!(bench.lock().unwrap().writes, 1);
    assert_eq!(bench.lock().unwrap().registers, [731, 0]);
    server.abort();
    Ok(())
}
