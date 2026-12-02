mod common;

use anyhow::Result;
use common::{channel, observe_frames, tag};
use std::{io::ErrorKind, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::oneshot,
    time::timeout,
};
use wirehub_core::{
    Access, DataType, FrameDirection, ProtocolDriver, Quality, Tag, Value, WriteRejected,
};
use wirehub_custom::CustomTcp;

#[tokio::test]
async fn one_request_supplies_multiple_typed_tags_and_point_errors() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let channel = channel("custom-tcp", &listener.local_addr()?.to_string());
    let fixture = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await?;
        let mut query = [0; 3];
        socket.read_exact(&mut query).await?;
        assert_eq!(query, [0x5A, 0xA5, 0x0F]);
        socket.write_all(&[0x78, 0x56, 0x34, 0x12]).await?;
        socket.write_all(&[0x00, 0x00, 0x80, 0x7F, 0x81]).await?;
        assert_eq!(socket.read(&mut [0]).await?, 0, "同一个批次只能查询一次");
        Ok::<_, anyhow::Error>(())
    });
    let mut session = CustomTcp.session(&channel, &channel.devices[0]);
    let mut frames = observe_frames(session.as_mut());
    session.connect().await?;
    let counter = tag("byte:0", DataType::UInt32);
    let bad_float = tag("byte:4", DataType::Float);
    let lowest_bit = tag("bit:8.0", DataType::Bool);
    let highest_bit = tag("bit:8.7", DataType::Bool);
    let clear_bit = tag("bit:8.1", DataType::Bool);
    let out_of_frame = tag("byte:9", DataType::UInt16);
    let points = [
        &counter,
        &bad_float,
        &lowest_bit,
        &highest_bit,
        &clear_bit,
        &out_of_frame,
    ];
    let readings = timeout(Duration::from_secs(3), session.read_batch(&points)).await??;
    assert_eq!(readings.len(), points.len());
    let point = readings[0].as_ref().unwrap();
    assert_eq!(point.value, Value::UInt32(0x1234_5678));
    assert_eq!(point.quality, Quality::Good);
    assert!(point.source_timestamp.is_none());
    assert!(readings[1].is_err());
    assert_eq!(readings[2].as_ref().unwrap().value, Value::Bool(true));
    assert_eq!(readings[3].as_ref().unwrap().value, Value::Bool(true));
    assert_eq!(readings[4].as_ref().unwrap().value, Value::Bool(false));
    assert!(readings[5].is_err());
    assert_eq!(
        frames.try_recv()?,
        (FrameDirection::Tx, vec![0x5A, 0xA5, 0x0F])
    );
    assert_eq!(
        frames.try_recv()?,
        (
            FrameDirection::Rx,
            vec![0x78, 0x56, 0x34, 0x12, 0x00, 0x00, 0x80, 0x7F, 0x81]
        )
    );
    assert!(frames.is_empty());
    session.disconnect().await?;
    timeout(Duration::from_secs(3), fixture).await???;
    Ok(())
}

#[tokio::test]
async fn partial_response_is_discarded_after_cancellation_and_reconnect() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut channel = channel("custom-tcp", &listener.local_addr()?.to_string());
    let device = &mut channel.devices[0];
    device.parameters.insert("byte_order".into(), "big".into());
    device.parameters.insert("response_bytes".into(), 2.into());
    let (reply_started, partial_reply) = oneshot::channel();
    let fixture = tokio::spawn(async move {
        let (mut first, _) = listener.accept().await?;
        let mut query = [0; 3];
        first.read_exact(&mut query).await?;
        assert_eq!(query, [0x5A, 0xA5, 0x0F]);
        first.write_all(&[0xAA]).await?;
        reply_started.send(()).unwrap();
        match first.read(&mut [0]).await {
            Ok(bytes) => assert_eq!(bytes, 0),
            // Windows may reset a socket that still has unread reply bytes when closed.
            Err(error) if error.kind() == ErrorKind::ConnectionReset => {}
            Err(error) => return Err(error.into()),
        }

        let (mut second, _) = listener.accept().await?;
        second.read_exact(&mut query).await?;
        assert_eq!(query, [0x5A, 0xA5, 0x0F]);
        second.write_all(&[0x12, 0x34]).await?;
        Ok::<_, anyhow::Error>(())
    });

    let tag = tag("byte:0", DataType::UInt16);
    let points = [&tag];
    let mut session = CustomTcp.session(&channel, &channel.devices[0]);
    let mut frames = observe_frames(session.as_mut());
    session.connect().await?;
    {
        let read = session.read_batch(&points);
        tokio::select! {
            started = timeout(Duration::from_secs(3), partial_reply) => started??,
            _ = read => panic!("缺少一个字节时查询不应完成"),
        }
    }
    assert!(!session.connected());
    assert_eq!(
        frames.try_recv()?,
        (FrameDirection::Tx, vec![0x5A, 0xA5, 0x0F])
    );
    assert!(frames.is_empty());
    session.connect().await?;
    let readings = timeout(Duration::from_secs(3), session.read_batch(&points)).await??;
    assert_eq!(readings[0].as_ref().unwrap().value, Value::UInt16(0x1234));
    assert_eq!(
        frames.try_recv()?,
        (FrameDirection::Tx, vec![0x5A, 0xA5, 0x0F])
    );
    assert_eq!(frames.try_recv()?, (FrameDirection::Rx, vec![0x12, 0x34]));
    assert!(frames.is_empty());
    timeout(Duration::from_secs(3), fixture).await???;
    Ok(())
}

#[tokio::test]
async fn premature_peer_close_fails_the_batch_and_disconnects() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let channel = channel("custom-tcp", &listener.local_addr()?.to_string());
    let fixture = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await?;
        socket.read_exact(&mut [0; 3]).await?;
        socket.write_all(&[0x00]).await?;
        socket.shutdown().await?;
        Ok::<_, anyhow::Error>(())
    });
    let mut session = CustomTcp.session(&channel, &channel.devices[0]);
    session.connect().await?;
    let point = tag("byte:0", DataType::UInt16);
    assert!(
        timeout(Duration::from_secs(3), session.read_batch(&[&point]))
            .await?
            .is_err()
    );
    assert!(!session.connected());
    timeout(Duration::from_secs(3), fixture).await???;
    Ok(())
}

#[tokio::test]
async fn validates_request_length_response_size_offsets_and_access() -> Result<()> {
    let channel = channel("custom-tcp", "127.0.0.1:12345");
    let mut device = channel.devices[0].clone();
    CustomTcp.validate(&channel, &device)?;
    for address in ["localhost:12345", "0.0.0.0:12345", "127.0.0.1:0"] {
        let mut invalid = device.clone();
        invalid.address = address.into();
        assert!(CustomTcp.validate(&channel, &invalid).is_err());
    }
    for request in ["", "11 2", "1 1", "0x0F", "aabb xyz", &"00".repeat(4097)] {
        let mut invalid = device.clone();
        invalid
            .parameters
            .insert("request_hex".into(), request.into());
        assert!(CustomTcp.validate(&channel, &invalid).is_err());
    }
    for response_bytes in [0, 65_537] {
        let mut invalid = device.clone();
        invalid
            .parameters
            .insert("response_bytes".into(), response_bytes.into());
        assert!(CustomTcp.validate(&channel, &invalid).is_err());
    }
    let mut invalid = device.clone();
    invalid
        .parameters
        .insert("byte_order".into(), "native".into());
    assert!(CustomTcp.validate(&channel, &invalid).is_err());
    for point in [
        tag("byte:999999999999999999999999", DataType::UInt16),
        tag("byte:8", DataType::UInt16),
        tag("byte:+1", DataType::UInt16),
        tag("bit:1.8", DataType::Bool),
        tag("bit:1.0", DataType::UInt16),
        tag("byte:1", DataType::String),
        Tag::new(
            "写".into(),
            "byte:0".into(),
            DataType::UInt16,
            Access::ReadWrite,
        ),
    ] {
        let mut invalid = device.clone();
        invalid.put_tag("点位", point);
        assert!(CustomTcp.validate(&channel, &invalid).is_err());
    }
    let point = tag("byte:8", DataType::Bool);
    device.put_tag("点位", point.clone());
    CustomTcp.validate(&channel, &device)?;
    let mut session = CustomTcp.session(&channel, &device);
    assert!(session.read_batch(&[]).await?.is_empty());
    assert!(
        session
            .write(&point, Value::Bool(true))
            .await
            .unwrap_err()
            .is::<WriteRejected>()
    );
    Ok(())
}
