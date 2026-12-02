#![cfg(target_os = "linux")]

use anyhow::{Context, Result};
use std::{
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::Notify, time::timeout};
use tokio_modbus::{
    ExceptionCode, Request, Response, SlaveRequest,
    server::{Service, rtu::Server},
};
use tokio_serial::{SerialPort, SerialStream};
use wirehub_core::{
    Access, Channel, DataType, Device, DriverSession, FrameDirection, ProtocolDriver, Tag, Value,
};
use wirehub_modbus::ModbusRtu;

struct Stations {
    registers: Mutex<BTreeMap<u8, u16>>,
    release_late_response: Arc<Notify>,
}

impl Service for Stations {
    type Request = SlaveRequest<'static>;
    type Response = Option<Response>;
    type Exception = ExceptionCode;
    type Future =
        Pin<Box<dyn Future<Output = std::result::Result<Self::Response, Self::Exception>> + Send>>;

    fn call(&self, inbound: Self::Request) -> Self::Future {
        let response = {
            let mut registers = self.registers.lock().unwrap();
            match (registers.get_mut(&inbound.slave), inbound.request) {
                (Some(register), Request::ReadHoldingRegisters(0, 1)) => {
                    Ok(Some(Response::ReadHoldingRegisters(vec![*register])))
                }
                (Some(register), Request::WriteSingleRegister(0, word)) => {
                    *register = word;
                    Ok(Some(Response::WriteSingleRegister(0, word)))
                }
                (None, _) => Ok(None),
                _ => Err(ExceptionCode::IllegalDataAddress),
            }
        };
        let release_late_response = self.release_late_response.clone();
        Box::pin(async move {
            if inbound.slave == 3 {
                release_late_response.notified().await;
            }
            response
        })
    }
}

fn device(port: &str, unit: u8) -> Device {
    Device {
        id: format!("unit-{unit}"),
        name: format!("从站 {unit}"),
        address: port.to_owned(),
        parameters: [
            ("unit_id".into(), unit.into()),
            ("parity".into(), "none".into()),
            ("response_timeout_ms".into(), 75.into()),
        ]
        .into(),
        scan_ms: 250,
        scan_mode: Default::default(),
        groups: Vec::new(),
    }
}

async fn register(session: &mut dyn DriverSession, tag: &Tag) -> Result<Value> {
    let reading = session
        .read_batch(&[tag])
        .await?
        .remove(0)
        .map_err(|error| anyhow::anyhow!("{}", error.0))?;
    Ok(reading.value)
}

#[tokio::test]
async fn shared_port_routes_and_traces_each_unit_after_a_late_response() -> Result<()> {
    timeout(Duration::from_secs(5), async {
        let (master, slave) = SerialStream::pair()?;
        let port = slave.name().context("没有虚拟串口名称")?;
        drop(slave);
        // Hold the slave side open so the virtual master remains readable while the driver
        // reopens its exclusive handle. Use a plain file so the fixture takes no serial flock.
        let keepalive = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&port)?;
        let release_late_response = Arc::new(Notify::new());
        let server = tokio::spawn(Server::new(master).serve_forever(Stations {
            registers: Mutex::new([(1, 100), (2, 200), (3, 300)].into()),
            release_late_response: release_late_response.clone(),
        }));
        let channel = Channel {
            name: "虚拟 RTU".into(),
            driver: "modbus-rtu".into(),
            parameters: Default::default(),
            timeout_ms: 500,
            reconnect_ms: 100,
            offline_backoff: None,
            devices: Vec::new(),
        };
        let tag = Tag::new(
            "寄存器".into(),
            "holding:0".into(),
            DataType::UInt16,
            Access::ReadWrite,
        );
        let driver = ModbusRtu::default();
        let mut first = driver.session(&channel, &device(&port, 1));
        let mut second = driver.session(&channel, &device(&port, 2));
        let mut offline = driver.session(&channel, &device(&port, 3));
        first.connect().await?;
        second.connect().await?;
        offline.connect().await?;
        let first_frames = watch_frames(first.as_mut());
        let second_frames = watch_frames(second.as_mut());
        let offline_frames = watch_frames(offline.as_mut());

        let (first_read, second_read) = tokio::join!(
            register(first.as_mut(), &tag),
            register(second.as_mut(), &tag)
        );
        assert_eq!(first_read?, Value::UInt16(100));
        assert_eq!(second_read?, Value::UInt16(200));

        first.write(&tag, Value::UInt16(145)).await?;
        let requested_tags = [&tag];
        let late_read = async {
            let outcome = offline.read_batch(&requested_tags).await;
            // Allow the fixture to send after the request has already timed out.
            release_late_response.notify_one();
            outcome
        };
        let (missing, healthy) = tokio::join!(late_read, register(second.as_mut(), &tag));
        assert!(
            format!("{:#}", missing.err().context("未及时应答的从站应超时")?).contains("应答超时")
        );
        assert_eq!(healthy?, Value::UInt16(200));
        assert_eq!(register(first.as_mut(), &tag).await?, Value::UInt16(145));

        let invalid = Tag::new(
            "不存在的寄存器".into(),
            "holding:32".into(),
            DataType::UInt16,
            Access::ReadOnly,
        );
        assert!(first.read_batch(&[&invalid]).await?.remove(0).is_err());
        first.disconnect().await?;
        assert_eq!(register(second.as_mut(), &tag).await?, Value::UInt16(200));
        second.disconnect().await?;
        offline.disconnect().await?;
        let first_frames = first_frames.lock().unwrap();
        let second_frames = second_frames.lock().unwrap();
        let offline_frames = offline_frames.lock().unwrap();
        assert_eq!(first_frames.len(), 8);
        assert_eq!(second_frames.len(), 6);
        assert_eq!(offline_frames.len(), 1);
        assert_eq!(first_frames[0].1, [1, 3, 0, 0, 0, 1, 0x84, 0x0a]);
        assert!(first_frames.iter().all(|(_, frame)| frame[0] == 1));
        assert!(second_frames.iter().all(|(_, frame)| frame[0] == 2));
        assert_eq!(offline_frames[0].0, FrameDirection::Tx);
        assert_eq!(offline_frames[0].1[0], 3);
        assert_eq!(first_frames[7].0, FrameDirection::Rx);
        assert_eq!(&first_frames[7].1[..3], &[1, 0x83, 2]);
        server.abort();
        drop(keepalive);
        Ok(())
    })
    .await?
}

type CapturedFrames = Arc<Mutex<Vec<(FrameDirection, Vec<u8>)>>>;

fn watch_frames(session: &mut dyn DriverSession) -> CapturedFrames {
    let frames = CapturedFrames::default();
    let captured = frames.clone();
    assert!(
        session.set_frame_observer(Arc::new(move |direction, frame| {
            captured.lock().unwrap().push((direction, frame.to_vec()));
        }))
    );
    frames
}
