use ads::{client::Command, index};
use anyhow::Result;
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    runtime::Handle,
    time::{sleep, timeout},
};
use wirehub_ads::BeckhoffAds;
use wirehub_core::*;

#[derive(Default)]
struct Bench {
    counter: i32,
    state_requests: usize,
    invalidated: bool,
    writes: usize,
    releases: usize,
    notification_adds: usize,
    notification_deletes: usize,
    notification_active: bool,
}

const NOTIFY_HANDLE: u32 = 99;
const SAMPLE_TIME: u64 = 133_485_408_001_234_567;

fn dword(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn write_read_reply(payload: Vec<u8>) -> Vec<u8> {
    let mut reply = 0u32.to_le_bytes().to_vec();
    reply.extend((payload.len() as u32).to_le_bytes());
    reply.extend(payload);
    reply
}

fn respond(bench: &mut Bench, command: u16, payload: &[u8]) -> Vec<u8> {
    match command {
        command if command == Command::ReadState as u16 => {
            bench.state_requests += 1;
            [0, 0, 0, 0, 5, 0, 0, 0].into()
        }
        command if command == Command::Read as u16 => {
            let mut blob = Vec::new();
            let strings = b"MAIN.Counter\0DINT\0\0";
            for field in [30 + strings.len() as u32, 0x4020, 100, 4, 3] {
                blob.extend(field.to_le_bytes());
            }
            for field in [0u16, 0, 12, 4, 0] {
                blob.extend(field.to_le_bytes());
            }
            blob.extend(strings);
            match dword(payload, 0) {
                index::SYM_UPLOAD_INFO2 => {
                    let mut header = vec![0; 64];
                    header[4..8].copy_from_slice(&(blob.len() as u32).to_le_bytes());
                    write_read_reply(header)
                }
                index::SYM_UPLOAD => write_read_reply(blob),
                group => panic!("未预期的符号组 {group:#x}"),
            }
        }
        command if command == Command::Write as u16 => {
            assert_eq!(dword(payload, 0), index::RW_SYMVAL_BYHANDLE);
            assert_eq!(dword(payload, 4), 41);
            bench.counter = i32::from_le_bytes(payload[12..16].try_into().unwrap());
            bench.writes += 1;
            0u32.to_le_bytes().to_vec()
        }
        command if command == Command::ReadWrite as u16 => match dword(payload, 0) {
            index::GET_SYMINFO_BYNAME_EX if &payload[16..] == b"MAIN.Counter\0" => {
                let strings = b"MAIN.Counter\0DINT\0\0";
                let total = 30 + strings.len() as u32;
                let mut entry = Vec::new();
                for field in [total, 0x4020, 100, 4, 3] {
                    entry.extend(field.to_le_bytes());
                }
                for field in [0u16, 0, 12, 4, 0] {
                    entry.extend(field.to_le_bytes());
                }
                entry.extend(strings);
                write_read_reply(entry)
            }
            index::GET_SYMINFO_BYNAME_EX => 0x710u32.to_le_bytes().to_vec(),
            index::GET_SYMHANDLE_BYNAME => write_read_reply(41u32.to_le_bytes().to_vec()),
            index::SUMUP_ADDDEVNOTE => {
                assert_eq!(dword(payload, 4), 1);
                assert_eq!(dword(payload, 16), index::RW_SYMVAL_BYHANDLE);
                assert_eq!(dword(payload, 20), 41);
                assert_eq!(dword(payload, 24), 4);
                assert_eq!(dword(payload, 28), 4);
                assert_eq!(dword(payload, 36), 50);
                bench.notification_adds += 1;
                bench.notification_active = true;
                let mut data = 0u32.to_le_bytes().to_vec();
                data.extend(NOTIFY_HANDLE.to_le_bytes());
                write_read_reply(data)
            }
            index::SUMUP_DELDEVNOTE => {
                assert_eq!(dword(payload, 4), 1);
                assert_eq!(dword(payload, 16), NOTIFY_HANDLE);
                bench.notification_deletes += 1;
                bench.notification_active = false;
                write_read_reply(vec![0; 4])
            }
            index::SUMUP_READ_EX => {
                let count = dword(payload, 4);
                assert_eq!(count, 1);
                assert_eq!(dword(payload, 16), index::RW_SYMVAL_BYHANDLE);
                assert_eq!(dword(payload, 20), 41);
                let status = if std::mem::take(&mut bench.invalidated) {
                    0x711u32
                } else {
                    0
                };
                let mut summed = status.to_le_bytes().to_vec();
                summed.extend(4u32.to_le_bytes());
                summed.extend(bench.counter.to_le_bytes());
                write_read_reply(summed)
            }
            index::SUMUP_WRITE => {
                let count = dword(payload, 4);
                assert_eq!(dword(payload, 16), index::RELEASE_SYMHANDLE);
                bench.releases += count as usize;
                write_read_reply(vec![0; count as usize * 4])
            }
            group => panic!("未预期的 ADS index group {group:#x}"),
        },
        command => panic!("未预期的 ADS 命令 {command}"),
    }
}

fn serve_connection(mut socket: TcpStream, bench: &Mutex<Bench>) -> std::io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(4)))?;
    socket.set_write_timeout(Some(Duration::from_secs(4)))?;
    loop {
        let mut prefix = [0u8; 6];
        socket.read_exact(&mut prefix)?;
        let length = dword(&prefix, 2) as usize;
        assert!((32..=8192).contains(&length));
        let mut packet = vec![0u8; length];
        socket.read_exact(&mut packet)?;
        let command = u16::from_le_bytes(packet[16..18].try_into().unwrap());
        let (payload, notification) = {
            let mut bench = bench.lock().unwrap();
            let reply = respond(&mut bench, command, &packet[32..]);
            let notification = (bench.notification_active && command == Command::Write as u16)
                .then_some(bench.counter);
            (reply, notification)
        };

        // AMS/TCP prefix, swapped AMS endpoints, response flag, data length and original invoke ID.
        let mut response = vec![0, 0];
        response.extend((32u32 + payload.len() as u32).to_le_bytes());
        response.extend(&packet[8..16]);
        response.extend(&packet[0..8]);
        response.extend(command.to_le_bytes());
        response.extend(5u16.to_le_bytes());
        response.extend((payload.len() as u32).to_le_bytes());
        response.extend(0u32.to_le_bytes());
        response.extend(&packet[28..32]);
        response.extend(payload);
        socket.write_all(&response)?;
        if let Some(value) = notification {
            send_notification(&mut socket, &packet, value)?;
        }
    }
}

fn send_notification(socket: &mut TcpStream, request: &[u8], value: i32) -> std::io::Result<()> {
    // A device notification is a separate unsolicited frame, outside the write response.
    let mut payload = 28u32.to_le_bytes().to_vec();
    payload.extend(1u32.to_le_bytes());
    payload.extend(SAMPLE_TIME.to_le_bytes());
    payload.extend(1u32.to_le_bytes());
    payload.extend(NOTIFY_HANDLE.to_le_bytes());
    payload.extend(4u32.to_le_bytes());
    payload.extend(value.to_le_bytes());

    let mut frame = vec![0, 0];
    frame.extend((32u32 + payload.len() as u32).to_le_bytes());
    frame.extend(&request[8..16]);
    frame.extend(&request[0..8]);
    frame.extend((Command::Notification as u16).to_le_bytes());
    frame.extend(4u16.to_le_bytes());
    frame.extend((payload.len() as u32).to_le_bytes());
    frame.extend(0u64.to_le_bytes());
    frame.extend(payload);
    socket.write_all(&frame)
}

fn project(endpoint: String) -> Project {
    let tag = Tag {
        id: "counter".into(),
        name: "计数".into(),
        address: "MAIN.Counter".into(),
        data_type: DataType::Int32,
        access: Access::ReadWrite,
        scan_ms: None,
        unit: "".into(),
        description: "".into(),
        scaling: None,
    };
    Project {
        format_version: 1,
        opc_ua: None,
        mqtt: None,
        name: "ADS 回环".into(),
        channels: vec![Channel {
            name: "ADS".into(),
            driver: "beckhoff-ads".into(),
            parameters: Default::default(),
            timeout_ms: 800,
            reconnect_ms: 150,
            offline_backoff: None,
            devices: vec![Device {
                id: "ads".into(),
                name: "ADS 测试设备".into(),
                address: endpoint,
                scan_ms: 50,
                scan_mode: Default::default(),
                parameters: [("ams_net_id".into(), "1.2.3.4.5.6".into())].into(),
                groups: vec![TagGroup {
                    name: "符号".into(),
                    tags: vec![
                        tag.clone(),
                        Tag {
                            id: "missing".into(),
                            address: "MAIN.Missing".into(),
                            access: Access::ReadOnly,
                            ..tag.clone()
                        },
                        Tag {
                            id: "wrong-type".into(),
                            data_type: DataType::Float,
                            access: Access::ReadOnly,
                            ..tag
                        },
                    ],
                }],
            }],
        }],
    }
}

async fn wait_for(
    engine: &Acquisition,
    predicate: impl Fn(&DeviceSnapshot) -> bool,
) -> DeviceSnapshot {
    timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = engine.snapshot("ads").unwrap();
            if predicate(&snapshot) {
                return snapshot;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("等待 ADS 结果超时")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subscriptions_keep_the_plc_timestamp_and_unregister_before_disconnect() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let mut project = project(listener.local_addr()?.to_string());
    project.channels[0].devices[0]
        .parameters
        .insert("notifications".into(), true.into());
    let bench = Arc::new(Mutex::new(Bench::default()));
    let peer = bench.clone();
    let server = std::thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        serve_connection(socket, &peer).unwrap_err();
    });
    let mut registry = DriverRegistry::default();
    registry.register(BeckhoffAds::default())?;
    let engine = Acquisition::start(&Handle::current(), &project, &registry)?;
    let initial = wait_for(&engine, |snapshot| snapshot.samples.len() == 3).await;
    assert_eq!(initial.samples["missing"].quality, Quality::Bad);
    assert_eq!(initial.samples["counter"].source_timestamp, None);

    let outcome = engine.write("ads", "counter", Value::Int32(73))?.await?;
    assert_eq!(outcome, WriteOutcome::Confirmed);
    let changed = timeout(
        Duration::from_secs(1),
        wait_for(&engine, |snapshot| {
            snapshot.samples["counter"].source_timestamp.is_some()
        }),
    )
    .await?;
    assert_eq!(changed.samples["counter"].value, Some(Value::Int32(73)));
    assert_eq!(
        changed.samples["counter"].source_timestamp,
        Some(std::time::UNIX_EPOCH + Duration::new(1_704_067_200, 123_456_700))
    );

    drop(engine);
    tokio::task::spawn_blocking(move || server.join().unwrap()).await?;
    let bench = bench.lock().unwrap();
    assert_eq!(bench.notification_adds, 1);
    assert_eq!(bench.notification_deletes, 1);
    assert_eq!(bench.releases, 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn validate_ams_symbol_metadata_sum_read_writes_and_restore_handles() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let project = project(listener.local_addr()?.to_string());
    let bench = Arc::new(Mutex::new(Bench {
        counter: -7,
        ..Default::default()
    }));
    let peer = bench.clone();
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (socket, _) = listener.accept().unwrap();
            serve_connection(socket, &peer).unwrap_err();
        }
    });
    let mut registry = DriverRegistry::default();
    registry.register(BeckhoffAds::default())?;
    let engine = Acquisition::start(&Handle::current(), &project, &registry)?;
    let initial = wait_for(&engine, |s| s.samples.len() == 3).await;
    assert_eq!(initial.samples["counter"].value, Some(Value::Int32(-7)));
    assert_eq!(initial.samples["missing"].quality, Quality::Bad);
    assert_eq!(
        initial.samples["wrong-type"].status,
        StatusCode::DeviceError
    );
    let entries = engine.browse("ads")?.await??;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].address, "MAIN.Counter");
    let outcome = engine.write("ads", "counter", Value::Int32(-42))?.await?;
    assert_eq!(outcome, WriteOutcome::Confirmed);
    wait_for(&engine, |s| {
        s.samples["counter"].value == Some(Value::Int32(-42))
    })
    .await;

    bench.lock().unwrap().invalidated = true;
    let invalidated = wait_for(&engine, |s| !s.connected && s.failures == 1).await;
    assert_eq!(invalidated.samples["counter"].quality, Quality::Bad);
    let recovered = wait_for(&engine, |s| {
        s.connected && s.samples["counter"].quality == Quality::Good
    })
    .await;
    assert_eq!(recovered.samples["counter"].value, Some(Value::Int32(-42)));

    drop(engine);
    tokio::task::spawn_blocking(move || server.join().unwrap()).await?;
    let bench = bench.lock().unwrap();
    assert_eq!(bench.state_requests, 2);
    assert_eq!(bench.writes, 1);
    assert_eq!(bench.releases, 2);
    Ok(())
}
