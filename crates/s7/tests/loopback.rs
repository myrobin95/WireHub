use anyhow::Result;
use rs_snap7::{
    Area, Client, ClientConfig,
    server::{Server, ServerConfig},
};
use std::{io, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use wirehub_core::{
    Access, Channel, DataType, Device, DriverSession, ProtocolDriver, Quality, ScanMode, Tag,
    Value, WriteRejected,
};
use wirehub_s7::SiemensS7;

fn configurations(endpoint: SocketAddr) -> (Channel, Device) {
    let channel = Channel {
        name: "S7".into(),
        driver: "siemens-s7".into(),
        parameters: Default::default(),
        timeout_ms: 1500,
        reconnect_ms: 100,
        offline_backoff: None,
        devices: Vec::new(),
    };
    let device = Device {
        id: "s7-loopback".into(),
        name: "S7 loopback".into(),
        address: endpoint.to_string(),
        parameters: Default::default(),
        scan_ms: 100,
        scan_mode: ScanMode::Periodic,
        groups: Vec::new(),
    };
    (channel, device)
}

fn point(address: &str, data_type: DataType, access: Access) -> Tag {
    Tag::new(address.into(), address.into(), data_type, access)
}

fn emulator() -> Result<Server> {
    Ok(Server::start(ServerConfig::new(SocketAddr::from((
        [127, 0, 0, 1],
        0,
    ))))?)
}

async fn connect(endpoint: SocketAddr) -> Result<Box<dyn DriverSession>> {
    let (channel, device) = configurations(endpoint);
    let mut session = SiemensS7.session(&channel, &device);
    session.connect().await?;
    Ok(session)
}

async fn receive_tpkt(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut header = [0u8; 4];
    stream.read_exact(&mut header).await?;
    // The TPKT length is big-endian and includes its own four-byte header.
    let packet_len = usize::from(u16::from_be_bytes([header[2], header[3]]));
    if header[..2] != [3, 0] || packet_len < header.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid TPKT header",
        ));
    }
    let mut packet = header.to_vec();
    packet.resize(packet_len, 0);
    stream.read_exact(&mut packet[header.len()..]).await?;
    Ok(packet)
}

async fn drop_first_job_reply(listener: &TcpListener, upstream: SocketAddr) -> io::Result<()> {
    let (mut downstream, _) = listener.accept().await?;
    let mut upstream = TcpStream::connect(upstream).await?;
    // Forward both handshakes (COTP connection and S7 setup), then close after one job reaches the PLC.
    for _ in 0..2 {
        upstream
            .write_all(&receive_tpkt(&mut downstream).await?)
            .await?;
        downstream
            .write_all(&receive_tpkt(&mut upstream).await?)
            .await?;
    }
    upstream
        .write_all(&receive_tpkt(&mut downstream).await?)
        .await?;
    receive_tpkt(&mut upstream).await?;
    Ok(())
}

#[test]
fn validates_connection_parameters_and_absolute_address_width() {
    let endpoint = SocketAddr::from(([127, 0, 0, 1], 102));
    let (channel, mut device) = configurations(endpoint);
    device.put_tag(
        "vars",
        point("%db3.dbw2", DataType::UInt16, Access::ReadWrite),
    );
    assert!(SiemensS7.validate(&channel, &device).is_ok());
    let mut custom = device.clone();
    custom.parameters.insert("rack".into(), 7u8.into());
    custom.parameters.insert("slot".into(), "31".into());
    assert!(SiemensS7.validate(&channel, &custom).is_ok());

    for (key, invalid) in [("rack", "8"), ("slot", "32"), ("slot", "cpu")] {
        let mut invalid_device = device.clone();
        invalid_device.parameters.insert(key.into(), invalid.into());
        assert!(
            SiemensS7.validate(&channel, &invalid_device).is_err(),
            "{key}={invalid}"
        );
    }

    for invalid in ["localhost:102", "127.0.0.1", "127.0.0.1:0"] {
        let mut invalid_device = device.clone();
        invalid_device.address = invalid.into();
        assert!(
            SiemensS7.validate(&channel, &invalid_device).is_err(),
            "{invalid}"
        );
    }

    for (address, data_type, access) in [
        ("DB1.DBX0.8", DataType::Bool, Access::ReadOnly),
        ("DB1.DBW2", DataType::Float, Access::ReadOnly),
        ("M0.0", DataType::Int16, Access::ReadOnly),
        ("DB65536.DBW0", DataType::Int16, Access::ReadOnly),
        ("DB1.DBD2097150", DataType::UInt32, Access::ReadOnly),
        ("DB1.DBD0", DataType::Double, Access::ReadOnly),
        ("I1.2", DataType::Bool, Access::ReadWrite),
    ] {
        let mut invalid_device = device.clone();
        invalid_device.put_tag("vars", point(address, data_type, access));
        assert!(
            SiemensS7.validate(&channel, &invalid_device).is_err(),
            "{address}"
        );
    }
}

#[tokio::test]
async fn reads_ordered_values_across_batches_with_independent_item_errors() -> Result<()> {
    let server = emulator()?;
    server.register_area(Area::Db, 1, vec![0xa4, 0, 0xfe, 0xdc, 0x41, 0x48, 0, 0])?;
    server.register_area(Area::Inputs, 0, vec![0, 0, 0xc0, 0x01])?;
    server.register_area(Area::Outputs, 0, vec![0x08])?;
    server.register_area(Area::Markers, 0, vec![0xff, 0xff, 0xff, 0xfb])?;
    let mut session = connect(server.local_addr()).await?;
    let tags = [
        point("DB1.DBX0.5", DataType::Bool, Access::ReadWrite),
        point("DB404.DBW2", DataType::Int16, Access::ReadOnly),
        point("DB1.DBW2", DataType::Int16, Access::ReadOnly),
        point("DB1.DBX0.8", DataType::Bool, Access::ReadOnly),
        point("DB1.DBD4", DataType::Float, Access::ReadOnly),
        point("%iw2", DataType::UInt16, Access::ReadOnly),
        point("Q0.3", DataType::Bool, Access::ReadWrite),
        point("MD0", DataType::Int32, Access::ReadOnly),
    ];
    let requested: Vec<_> = tags.iter().cycle().take(43).collect();
    let readings = session.read_batch(&requested).await?;
    assert_eq!(readings.len(), 43);
    let expected = [
        Some(Value::Bool(true)),
        None,
        Some(Value::Int16(-292)),
        None,
        Some(Value::Float(12.5)),
        Some(Value::UInt16(0xc001)),
        Some(Value::Bool(true)),
        Some(Value::Int32(-5)),
    ];
    for (reading, expected) in readings.iter().zip(expected.iter().cycle()) {
        if let Some(value) = expected {
            let reading = reading.as_ref().unwrap();
            assert_eq!(&reading.value, value);
            assert_eq!(reading.quality, Quality::Good);
            assert!(reading.source_timestamp.is_none());
        } else {
            assert!(reading.is_err());
        }
    }
    assert!(session.connected());
    session.disconnect().await?;
    assert!(!session.connected());
    Ok(())
}

#[tokio::test]
async fn acknowledges_writes_and_preserves_adjacent_bits() -> Result<()> {
    let server = emulator()?;
    server.register_area(Area::Db, 1, vec![0xa4, 0, 0, 0, 0, 0, 0, 0])?;
    server.register_area(Area::Inputs, 0, vec![0x01])?;
    server.register_area(Area::Outputs, 0, vec![0x08])?;
    let mut session = connect(server.local_addr()).await?;
    let probe = Client::connect(ClientConfig::new(server.local_addr(), 0, 1)?).await?;

    for (address, value) in [
        ("DB1.DBX0.1", Value::Bool(true)),
        ("DB1.DBX0.5", Value::Bool(false)),
        ("DB1.DBW2", Value::Int16(-42)),
        ("DB1.DBD4", Value::UInt32(0x8123_4567)),
        ("Q0.0", Value::Bool(true)),
    ] {
        let tag = point(address, value.data_type(), Access::ReadWrite);
        session.write(&tag, value).await?;
    }
    assert_eq!(
        probe.db_read(1, 0, 8).await?,
        [0x86, 0, 0xff, 0xd6, 0x81, 0x23, 0x45, 0x67]
    );
    assert_eq!(probe.ab_read(0, 1).await?, [0x09]);

    for (tag, value) in [
        (
            point("I0.0", DataType::Bool, Access::ReadWrite),
            Value::Bool(false),
        ),
        (
            point("Q0.3", DataType::Bool, Access::ReadOnly),
            Value::Bool(false),
        ),
        (
            point("DB1.DBW2", DataType::Int16, Access::ReadWrite),
            Value::UInt16(0),
        ),
        (
            point("DB404.DBW2", DataType::Int16, Access::ReadWrite),
            Value::Int16(1),
        ),
        (
            point("DB1.DBD4", DataType::Float, Access::ReadWrite),
            Value::Float(f32::NAN),
        ),
    ] {
        let error = session.write(&tag, value).await.unwrap_err();
        assert!(error.is::<WriteRejected>(), "{error:#}");
    }
    assert_eq!(probe.eb_read(0, 1).await?, [0x01]);
    assert_eq!(probe.ab_read(0, 1).await?, [0x09]);
    assert_eq!(
        probe.db_read(1, 2, 6).await?,
        [0xff, 0xd6, 0x81, 0x23, 0x45, 0x67]
    );
    assert!(session.connected());
    Ok(())
}

#[tokio::test]
async fn reports_transport_loss_at_batch_level_and_allows_reconnecting() -> Result<()> {
    let server = emulator()?;
    server.register_area(Area::Db, 1, vec![0x00, 0x2a])?;
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
    let endpoint = listener.local_addr()?;
    let upstream = server.local_addr();
    let relay = tokio::spawn(async move {
        drop_first_job_reply(&listener, upstream).await?;
        let (mut downstream, _) = listener.accept().await?;
        let mut upstream = TcpStream::connect(upstream).await?;
        copy_bidirectional(&mut downstream, &mut upstream).await?;
        io::Result::Ok(())
    });
    let mut session = connect(endpoint).await?;
    let tag = point("DB1.DBW0", DataType::Int16, Access::ReadWrite);

    assert!(session.read_batch(&[&tag]).await.is_err());
    assert!(!session.connected());
    session.connect().await?;
    assert_eq!(
        session.read_batch(&[&tag]).await?[0]
            .as_ref()
            .unwrap()
            .value,
        Value::Int16(42)
    );
    session.disconnect().await?;
    timeout(Duration::from_secs(3), relay).await???;
    Ok(())
}

#[tokio::test]
async fn lost_write_reply_is_not_reported_as_confirmed_rejection() -> Result<()> {
    let server = emulator()?;
    let memory = server.register_area(Area::Db, 1, vec![0x00, 0x2a])?;
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
    let endpoint = listener.local_addr()?;
    let upstream = server.local_addr();
    let relay = tokio::spawn(async move { drop_first_job_reply(&listener, upstream).await });
    let mut session = connect(endpoint).await?;
    let tag = point("DB1.DBW0", DataType::Int16, Access::ReadWrite);

    let error = session.write(&tag, Value::Int16(21)).await.unwrap_err();
    assert!(!error.is::<WriteRejected>(), "{error:#}");
    assert!(!session.connected());
    timeout(Duration::from_secs(3), relay).await???;
    assert_eq!(memory.snapshot()?, [0x00, 0x15]);
    Ok(())
}
