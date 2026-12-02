use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::time::{Duration, UNIX_EPOCH};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    runtime::Handle,
    time::{sleep, timeout},
};
use wirehub_core::{Acquisition, AcquisitionAccess, DeviceSnapshot, DriverRegistry, Project};
use wirehub_mqtt::{MqttConfig, MqttConnectionState, MqttPublisher, validate_config};
use wirehub_simulator::{Simulator, add_device};

const DEADLINE: Duration = Duration::from_secs(5);
const DEVICE_ID: &str = "line/东";
const TAG_ID: &str = "tag+#%";

#[test]
fn plaintext_rejects_external_hosts_and_credentials() {
    let mut config = MqttConfig {
        enabled: true,
        host: "192.0.2.100".into(),
        tls: false,
        ..MqttConfig::default()
    };
    assert!(validate_config(&config).is_err());
    config.host = "127.0.0.1".into();
    assert!(validate_config(&config).is_ok());
    config.username = Some("operator".into());
    config.password_env = Some("WIREHUB_MQTT_TEST_PASSWORD".into());
    assert!(validate_config(&config).is_err());
    config.tls = true;
    assert!(validate_config(&config).is_ok());
}

#[tokio::test]
async fn invalid_tls_handshake_cannot_downgrade_to_plaintext() -> Result<()> {
    let broker = TcpListener::bind("127.0.0.1:0").await?;
    let config = MqttConfig {
        enabled: true,
        host: "127.0.0.1".into(),
        port: broker.local_addr()?.port(),
        ..MqttConfig::default()
    };
    let (project, _) = fixture();
    let publisher = MqttPublisher::start(
        &Handle::current(),
        &config,
        &project,
        AcquisitionAccess::default(),
    )?;

    let (mut connection, _) = timeout(DEADLINE, broker.accept()).await??;
    let record_type = timeout(DEADLINE, connection.read_u8()).await??;
    assert_eq!(record_type, 0x16); // TLS Handshake, not a plaintext MQTT CONNECT.
    acknowledge(&mut connection).await?;
    connection.shutdown().await?;
    wait_for_retry(&publisher).await?;
    assert_eq!(publisher.status().published_messages, 0);
    assert!(publisher.status().last_error.is_some());

    let (mut connection, _) = timeout(DEADLINE, broker.accept()).await??;
    assert_eq!(timeout(DEADLINE, connection.read_u8()).await??, 0x16);
    publisher.stop().await;
    Ok(())
}

#[tokio::test]
async fn publishes_latest_sample_with_escaped_ids_and_reconnects_without_replay() -> Result<()> {
    let broker = TcpListener::bind("127.0.0.1:0").await?;
    let config = MqttConfig {
        enabled: true,
        host: "127.0.0.1".into(),
        port: broker.local_addr()?.port(),
        tls: false,
        publish_interval_ms: 50,
        ..MqttConfig::default()
    };
    let (project, registry) = fixture();
    let runtime = Handle::current();
    let acquisition = Acquisition::start(&runtime, &project, &registry)?;
    timeout(DEADLINE, wait_for_sample(&acquisition)).await?;
    let publisher = MqttPublisher::start(&runtime, &config, &project, acquisition.access())?;

    let mut broker_connection = accept_client(&broker).await?;
    acknowledge(&mut broker_connection).await?;
    let (topic, payload) = read_publish(&mut broker_connection).await?;
    assert_eq!(topic, "wirehub/v1/line%2F%E4%B8%9C/tag%2B%23%25");
    assert_eq!(payload["schema_version"], 1);
    assert_eq!(payload["device_id"], DEVICE_ID);
    assert_eq!(payload["tag_id"], TAG_ID);
    assert_eq!(payload["data_type"], "UInt32");
    assert_eq!(payload["quality"], "Good");
    assert_eq!(payload["status"], "Ok");
    assert!(payload["value"].is_u64());
    let first_source_time = payload["source_timestamp_unix_ms"].as_i64().unwrap();
    let first_server_time = payload["server_timestamp_unix_ms"].as_i64().unwrap();
    assert!(first_source_time > 0 && first_source_time <= first_server_time);
    assert_eq!(publisher.status().state, MqttConnectionState::Connected);

    drop(broker_connection);
    wait_for_retry(&publisher).await?;
    let mut broker_connection = accept_client(&broker).await?;
    let published_before_connack = publisher.status().published_messages;
    sleep(Duration::from_millis(150)).await;
    assert_eq!(
        publisher.status().published_messages,
        published_before_connack
    );

    let latest_snapshot = acquisition.snapshot(DEVICE_ID).unwrap();
    let before_connack_ms = latest_snapshot.samples[TAG_ID]
        .server_timestamp
        .duration_since(UNIX_EPOCH)?
        .as_millis() as i64;
    acknowledge(&mut broker_connection).await?;
    let (topic, payload) = read_publish(&mut broker_connection).await?;
    assert_eq!(topic, "wirehub/v1/line%2F%E4%B8%9C/tag%2B%23%25");
    let new_server_time = payload["server_timestamp_unix_ms"].as_i64().unwrap();
    assert!(new_server_time >= before_connack_ms && new_server_time > first_server_time);

    timeout(DEADLINE, publisher.stop()).await?;
    // A packet already in the socket can precede EOF when shutdown races with a tick.
    timeout(DEADLINE, async {
        let mut remaining = Vec::new();
        broker_connection.read_to_end(&mut remaining).await
    })
    .await??;
    Ok(())
}

async fn wait_for_retry(publisher: &MqttPublisher) -> Result<()> {
    timeout(DEADLINE, async {
        while publisher.status().state != MqttConnectionState::Retrying {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    Ok(())
}

fn fixture() -> (Project, DriverRegistry) {
    let mut project = Project::empty("MQTT 测试");
    add_device(&mut project);
    let device = &mut project.channels[0].devices[0];
    device.id = DEVICE_ID.into();
    device.scan_ms = 10;
    let points = &mut device.groups[0].tags;
    points.retain(|tag| tag.address == "cycles");
    points[0].id = TAG_ID.into();

    let mut registry = DriverRegistry::default();
    registry.register(Simulator).unwrap();
    (project, registry)
}

async fn wait_for_sample(acquisition: &Acquisition) -> DeviceSnapshot {
    loop {
        let snapshot = acquisition.snapshot(DEVICE_ID).unwrap();
        if snapshot.samples.contains_key(TAG_ID) {
            return snapshot;
        }
        sleep(Duration::from_millis(5)).await;
    }
}

async fn accept_client(listener: &TcpListener) -> Result<TcpStream> {
    let (mut stream, _) = timeout(DEADLINE, listener.accept()).await??;
    let (header, body) = timeout(DEADLINE, read_packet(&mut stream)).await??;
    assert_eq!(header, 0x10);
    assert_eq!(&body[..7], b"\0\x04MQTT\x04");
    assert_eq!(body[7], 0x02); // Clean session and no credentials or last will.
    Ok(stream)
}

async fn acknowledge(stream: &mut TcpStream) -> Result<()> {
    timeout(DEADLINE, stream.write_all(&[0x20, 0x02, 0, 0])).await??;
    Ok(())
}

async fn read_publish(stream: &mut TcpStream) -> Result<(String, Value)> {
    let (header, body) = timeout(DEADLINE, read_packet(stream)).await??;
    assert_eq!(header, 0x30); // PUBLISH, QoS 0, no retain.
    let topic_length = u16::from_be_bytes([body[0], body[1]]) as usize;
    let topic_end = topic_length + 2;
    let topic = std::str::from_utf8(&body[2..topic_end])?.to_owned();
    let payload = serde_json::from_slice(&body[topic_end..]).context("MQTT 发布内容应为 JSON")?;
    Ok((topic, payload))
}

async fn read_packet(stream: &mut TcpStream) -> Result<(u8, Vec<u8>)> {
    let header = stream.read_u8().await?;
    let mut length = 0;
    // MQTT 剩余长度使用最多四个七位组，最高位表示下一个组。
    for shift in [0, 7, 14, 21] {
        let byte = stream.read_u8().await?;
        length |= usize::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            let mut body = vec![0; length];
            stream.read_exact(&mut body).await?;
            return Ok((header, body));
        }
    }
    bail!("本地 MQTT 测试收到无效报文长度")
}
