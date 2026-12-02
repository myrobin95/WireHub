use anyhow::Result;
use std::{
    io::ErrorKind,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::timeout,
};
use wirehub_core::{
    Access, Channel, DataType, Device, FrameDirection, ProtocolDriver, Quality, Tag, Value,
    WriteRejected,
};
use wirehub_mc::MitsubishiMc;

fn channel(address: SocketAddr) -> Channel {
    Channel {
        name: "MC 测试".into(),
        driver: "mitsubishi-mc".into(),
        parameters: Default::default(),
        timeout_ms: 500,
        reconnect_ms: 100,
        offline_backoff: None,
        devices: vec![Device {
            id: "melsec".into(),
            name: "本地回环设备".into(),
            address: address.to_string(),
            scan_ms: 100,
            scan_mode: Default::default(),
            parameters: Default::default(),
            groups: Vec::new(),
        }],
    }
}

fn tag(address: &str, data_type: DataType, access: Access) -> Tag {
    Tag::new(address.into(), address.into(), data_type, access)
}

async fn request(socket: &mut TcpStream) -> Result<Vec<u8>> {
    let mut header = [0; 9];
    socket.read_exact(&mut header).await?;
    assert_eq!(header[..7], [0x50, 0, 0, 0xFF, 0xFF, 0x03, 0]);
    let length = u16::from_le_bytes([header[7], header[8]]) as usize;
    let mut body = vec![0; length];
    socket.read_exact(&mut body).await?;
    assert_eq!(&body[..2], &[1, 0]);
    Ok(body[2..].to_vec())
}

fn response(body: &[u8]) -> Vec<u8> {
    let mut frame = vec![0xD0, 0, 0, 0xFF, 0xFF, 0x03, 0];
    frame.extend_from_slice(&(body.len() as u16).to_le_bytes());
    frame.extend_from_slice(body);
    frame
}

async fn assert_socket_closed(socket: &mut TcpStream) -> Result<()> {
    match socket.read(&mut [0]).await {
        Ok(bytes) => assert_eq!(bytes, 0, "客户端在同一连接上发送了额外请求"),
        // A malformed reply can leave unread bytes and cause TCP to close with a reset.
        Err(error) if error.kind() == ErrorKind::ConnectionReset => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

#[tokio::test]
async fn reads_contiguous_words_and_bits_in_input_order() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let channel = channel(listener.local_addr()?);
    let fixture = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await?;

        assert_eq!(
            request(&mut socket).await?,
            [1, 4, 0, 0, 0x64, 0, 0, 0xA8, 3, 0]
        );
        let words = response(&[0, 0, 0x78, 0x56, 0x34, 0x12, 0xFF, 0xFF]);
        // TCP may deliver the frame header and payload independently.
        socket.write_all(&words[..4]).await?;
        socket.write_all(&words[4..]).await?;

        assert_eq!(
            request(&mut socket).await?,
            [1, 4, 1, 0, 0, 0, 0, 0x90, 3, 0]
        );
        socket.write_all(&response(&[0, 0, 0x10, 0x10])).await?;

        assert_eq!(
            request(&mut socket).await?,
            [1, 4, 1, 0, 0x1A, 0, 0, 0x9C, 1, 0]
        );
        socket.write_all(&response(&[0, 0, 0x00])).await?;
        Ok::<_, anyhow::Error>(())
    });

    let device = &channel.devices[0];
    let mut session = MitsubishiMc.session(&channel, device);
    session.connect().await?;
    let d100 = tag("D100", DataType::UInt32, Access::ReadOnly);
    let d102 = tag("d102", DataType::Int16, Access::ReadOnly);
    let m0 = tag("M0", DataType::Bool, Access::ReadOnly);
    let m1 = tag("M1", DataType::Bool, Access::ReadOnly);
    let m2 = tag("M2", DataType::Bool, Access::ReadOnly);
    let x1a = tag("X1a", DataType::Bool, Access::ReadOnly);
    let tags = [&x1a, &d102, &m2, &d100, &m1, &m0];
    let readings = timeout(Duration::from_secs(3), session.read_batch(&tags)).await??;
    let values: Vec<_> = readings
        .into_iter()
        .map(|reading| {
            let reading = reading.unwrap();
            assert_eq!(reading.quality, Quality::Good);
            assert!(reading.source_timestamp.is_none());
            reading.value
        })
        .collect();
    assert_eq!(
        values,
        [
            Value::Bool(false),
            Value::Int16(-1),
            Value::Bool(true),
            Value::UInt32(0x1234_5678),
            Value::Bool(false),
            Value::Bool(true),
        ]
    );
    fixture.await??;
    Ok(())
}

#[tokio::test]
async fn checks_write_confirmation_and_preserves_connection_after_plc_rejection() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let channel = channel(listener.local_addr()?);
    let fixture = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await?;

        assert_eq!(
            request(&mut socket).await?,
            [
                1, 0x14, 0, 0, 0x01, 0x23, 0x01, 0xB4, 2, 0, 0x78, 0x56, 0x34, 0x12
            ]
        );
        socket.write_all(&response(&[0, 0])).await?;

        assert_eq!(
            request(&mut socket).await?,
            [1, 0x14, 1, 0, 0, 0, 0, 0x90, 1, 0, 0x10]
        );
        let rejected = [0x51, 0xC0, 0, 0xFF, 0xFF, 0x03, 0, 1, 0x14, 1, 0];
        socket.write_all(&response(&rejected)).await?;

        assert_eq!(
            request(&mut socket).await?,
            [1, 4, 1, 0, 0x0F, 0, 0, 0xA0, 1, 0]
        );
        socket.write_all(&response(&[0, 0, 0x10])).await?;
        Ok::<_, anyhow::Error>(())
    });

    let mut session = MitsubishiMc.session(&channel, &channel.devices[0]);
    session.connect().await?;
    let register = tag("W12301", DataType::UInt32, Access::ReadWrite);
    let relay = tag("M0", DataType::Bool, Access::ReadWrite);
    let link = tag("BF", DataType::Bool, Access::ReadOnly);
    timeout(Duration::from_secs(3), async {
        session.write(&register, Value::UInt32(0x1234_5678)).await?;
        let rejected = session.write(&relay, Value::Bool(true)).await.unwrap_err();
        assert!(rejected.is::<WriteRejected>());
        assert!(rejected.to_string().contains("0xC051"));
        assert!(session.connected());
        assert_eq!(
            session.read_batch(&[&link]).await?[0]
                .as_ref()
                .unwrap()
                .value,
            Value::Bool(true)
        );
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    fixture.await??;
    Ok(())
}

#[tokio::test]
async fn read_rejection_marks_only_the_rejected_span_and_invalid_tags() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let channel = channel(listener.local_addr()?);
    let fixture = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await?;
        assert_eq!(
            request(&mut socket).await?,
            [1, 4, 0, 0, 0, 0, 0, 0xA8, 1, 0]
        );
        // The error responding station differs from the destination in the frame header.
        let rejected = [0x51, 0xC0, 0x01, 0x02, 0xFF, 0x03, 0, 1, 4, 0, 0];
        socket.write_all(&response(&rejected)).await?;

        assert_eq!(
            request(&mut socket).await?,
            [1, 4, 0, 0, 2, 0, 0, 0xA8, 1, 0]
        );
        socket.write_all(&response(&[0, 0, 0x2A, 0])).await?;
        Ok::<_, anyhow::Error>(())
    });

    let mut session = MitsubishiMc.session(&channel, &channel.devices[0]);
    let frames = Arc::new(Mutex::new(Vec::new()));
    let observed = frames.clone();
    assert!(
        session.set_frame_observer(Arc::new(move |direction, bytes| {
            observed.lock().unwrap().push((direction, bytes.to_vec()));
        }))
    );
    session.connect().await?;
    let good = tag("D2", DataType::UInt16, Access::ReadOnly);
    let invalid = tag("D0", DataType::Bool, Access::ReadOnly);
    let rejected = tag("D0", DataType::UInt16, Access::ReadOnly);
    let reads = timeout(
        Duration::from_secs(3),
        session.read_batch(&[&good, &invalid, &rejected]),
    )
    .await??;
    assert_eq!(reads[0].as_ref().unwrap().value, Value::UInt16(42));
    assert!(matches!(&reads[1], Err(error) if error.0.contains("字设备")));
    assert!(matches!(&reads[2], Err(error) if error.0.contains("0xC051")));
    assert!(session.connected());
    fixture.await??;
    let mut rejected_request = vec![0x50, 0, 0, 0xFF, 0xFF, 0x03, 0, 12, 0, 1, 0, 1, 4, 0, 0];
    rejected_request.extend_from_slice(&[0, 0, 0, 0xA8, 1, 0]);
    let mut good_request = rejected_request.clone();
    good_request[15] = 2;
    assert_eq!(
        *frames.lock().unwrap(),
        [
            (FrameDirection::Tx, rejected_request),
            (
                FrameDirection::Rx,
                response(&[0x51, 0xC0, 0x01, 0x02, 0xFF, 0x03, 0, 1, 4, 0, 0])
            ),
            (FrameDirection::Tx, good_request),
            (FrameDirection::Rx, response(&[0, 0, 0x2A, 0])),
        ],
    );
    Ok(())
}

#[tokio::test]
async fn invalid_write_reply_closes_socket_without_replaying_the_request() -> Result<()> {
    for body in [
        vec![0, 0, 1],
        vec![0x51, 0xC0, 0, 0xFF, 0xFF, 0x03, 0, 1, 4, 1, 0],
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let channel = channel(listener.local_addr()?);
        let fixture = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await?;
            assert_eq!(
                request(&mut socket).await?,
                [1, 0x14, 1, 0, 0x1F, 0, 0, 0x9D, 1, 0, 0x00]
            );
            socket.write_all(&response(&body)).await?;
            assert_socket_closed(&mut socket).await?;
            Ok::<_, anyhow::Error>(())
        });

        let mut session = MitsubishiMc.session(&channel, &channel.devices[0]);
        let directions = Arc::new(Mutex::new(Vec::new()));
        let observed = directions.clone();
        assert!(session.set_frame_observer(Arc::new(move |direction, _| {
            observed.lock().unwrap().push(direction);
        })));
        session.connect().await?;
        let output = tag("Y1F", DataType::Bool, Access::ReadWrite);
        let error = timeout(
            Duration::from_secs(3),
            session.write(&output, Value::Bool(false)),
        )
        .await?
        .unwrap_err();
        assert!(!error.is::<WriteRejected>());
        assert!(!session.connected());
        assert_eq!(*directions.lock().unwrap(), [FrameDirection::Tx]);
        timeout(Duration::from_secs(3), fixture).await???;
    }
    Ok(())
}

#[tokio::test]
async fn rejects_invalid_read_header_lengths_routes_and_nibbles() -> Result<()> {
    let mut unreasonable_length = response(&[]);
    unreasonable_length[7..9].copy_from_slice(&u16::MAX.to_le_bytes());
    let mut wrong_route = response(&[0, 0, 0x10]);
    wrong_route[3] = 1;
    let mut wrong_subheader = response(&[0, 0, 0x10]);
    wrong_subheader[0] = 0xD4;
    for frame in [
        unreasonable_length,
        wrong_route,
        wrong_subheader,
        response(&[0]),
        response(&[0, 0, 0x20]),
        response(&[0, 0, 0x11]),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let channel = channel(listener.local_addr()?);
        let fixture = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await?;
            request(&mut socket).await?;
            socket.write_all(&frame).await?;
            assert_socket_closed(&mut socket).await?;
            Ok::<_, anyhow::Error>(())
        });
        let mut session = MitsubishiMc.session(&channel, &channel.devices[0]);
        session.connect().await?;
        let relay = tag("M0", DataType::Bool, Access::ReadOnly);
        assert!(
            timeout(Duration::from_secs(3), session.read_batch(&[&relay]))
                .await?
                .is_err()
        );
        assert!(!session.connected());
        timeout(Duration::from_secs(3), fixture).await???;
    }
    Ok(())
}

#[tokio::test]
async fn cancelling_a_write_drops_the_in_flight_connection() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let channel = channel(listener.local_addr()?);
    let (seen, sent) = oneshot::channel();
    let fixture = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await?;
        assert_eq!(
            request(&mut socket).await?,
            [1, 0x14, 1, 0, 0, 0, 0, 0x90, 1, 0, 0x10]
        );
        seen.send(()).unwrap();
        assert_socket_closed(&mut socket).await?;
        Ok::<_, anyhow::Error>(())
    });
    let mut session = MitsubishiMc.session(&channel, &channel.devices[0]);
    session.connect().await?;
    let relay = tag("M0", DataType::Bool, Access::ReadWrite);
    {
        let write = session.write(&relay, Value::Bool(true));
        tokio::select! {
            status = timeout(Duration::from_secs(3), sent) => status??,
            _ = write => panic!("确认帧到达前提前结束写入"),
        }
    }
    assert!(!session.connected());
    timeout(Duration::from_secs(3), fixture).await???;
    Ok(())
}

#[tokio::test]
async fn validates_address_types_ranges_and_read_only_access_before_sending() -> Result<()> {
    let mut channel = channel("127.0.0.1:1".parse()?);
    let mut device = channel.devices.remove(0);
    let good = tag("WFFFFFF", DataType::UInt16, Access::ReadOnly);
    device.put_tag("检查", good.clone());
    MitsubishiMc.validate(&channel, &device)?;
    for invalid in [
        tag("WFFFFFF", DataType::UInt32, Access::ReadOnly),
        tag("W1000000", DataType::UInt16, Access::ReadOnly),
        tag("D1A", DataType::UInt16, Access::ReadOnly),
        tag("D+1", DataType::UInt16, Access::ReadOnly),
        tag("D0", DataType::Bool, Access::ReadOnly),
        tag("M0", DataType::UInt16, Access::ReadOnly),
        tag("X0", DataType::Bool, Access::ReadWrite),
        tag("E0", DataType::UInt16, Access::ReadOnly),
    ] {
        let mut invalid_device = device.clone();
        invalid_device.put_tag("检查", invalid);
        assert!(MitsubishiMc.validate(&channel, &invalid_device).is_err());
    }
    let input = tag("X0", DataType::Bool, Access::ReadOnly);
    let mut session = MitsubishiMc.session(&channel, &device);
    assert!(
        session
            .write(&input, Value::Bool(true))
            .await
            .unwrap_err()
            .is::<WriteRejected>()
    );
    assert!(
        session
            .write(&good, Value::UInt16(1))
            .await
            .unwrap_err()
            .is::<WriteRejected>()
    );
    Ok(())
}
