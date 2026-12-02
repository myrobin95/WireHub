mod common;

use anyhow::Result;
use common::{channel, observe_frames, tag};
use wirehub_core::{DataType, Project, ProtocolDriver};
use wirehub_custom::CustomSerial;

#[cfg(windows)]
const PORT: &str = "COM4";
#[cfg(windows)]
const PORT_ALIAS: &str = r"\\.\com04";
#[cfg(not(windows))]
const PORT: &str = "/dev/wirehub-test-tty";
#[cfg(not(windows))]
const PORT_ALIAS: &str = "/dev/./wirehub-test-tty";

#[test]
fn rejects_serial_aliases_shared_with_another_device_or_modbus() {
    let mut project = Project::empty("串口占用验证");
    let custom = channel("custom-serial", PORT);
    let mut other = channel("custom-serial", PORT_ALIAS);
    other.name = "第二个串口通道".into();
    other.devices[0].id = "other-device".into();
    CustomSerial.validate(&custom, &custom.devices[0]).unwrap();
    project.channels.push(custom);
    project.channels.push(other.clone());
    assert!(CustomSerial.validate_project(&project).is_err());

    other.driver = "modbus-rtu".into();
    project.channels[1] = other;
    assert!(CustomSerial.validate_project(&project).is_err());
    project.channels.reverse();
    assert!(CustomSerial.validate_project(&project).is_err());
    project.channels.remove(0);
    CustomSerial.validate_project(&project).unwrap();
}

#[test]
fn validates_serial_path_parameters_and_tag_bounds() -> Result<()> {
    let channel = channel("custom-serial", PORT);
    let mut device = channel.devices[0].clone();
    device.parameters.insert("baud_rate".into(), 9_600.into());
    device.parameters.insert("parity".into(), "none".into());
    device.parameters.insert("stop_bits".into(), 2.into());
    device.put_tag("传感器", tag("bit:8.7", DataType::Bool));
    CustomSerial.validate(&channel, &device)?;
    let mut session = CustomSerial.session(&channel, &device);
    let frames = observe_frames(session.as_mut());
    assert!(frames.is_empty());

    for (key, value) in [
        ("baud_rate", 0.into()),
        ("baud_rate", "9600".into()),
        ("parity", "mark".into()),
        ("stop_bits", 1.5.into()),
        ("unknown", true.into()),
    ] {
        let mut invalid = device.clone();
        invalid.parameters.insert(key.into(), value);
        assert!(CustomSerial.validate(&channel, &invalid).is_err());
    }
    device.address = "relative-port".into();
    assert!(CustomSerial.validate(&channel, &device).is_err());
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn virtual_port_flushes_a_late_partial_response_before_serving_a_new_query() -> Result<()> {
    use anyhow::Context;
    use std::time::Duration;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        sync::oneshot,
        time::timeout,
    };
    use tokio_serial::{SerialPort, SerialStream};
    use wirehub_core::{FrameDirection, Value};

    let (mut master, slave) = SerialStream::pair()?;
    let port = slave.name().context("没有虚拟串口名称")?;
    drop(slave);
    // Keep the master alive while the driver releases and reopens the exclusive device handle.
    let _keepalive = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&port)?;
    let mut channel = channel("custom-serial", &port);
    let device = &mut channel.devices[0];
    device.parameters.insert("parity".into(), "none".into());
    device.parameters.insert("response_bytes".into(), 2.into());
    let (reply_started, partial_reply) = oneshot::channel();
    let (cancelled, cancelled_reply) = oneshot::channel();
    let fixture = tokio::spawn(async move {
        let mut query = [0; 3];
        master.read_exact(&mut query).await?;
        assert_eq!(query, [0x5A, 0xA5, 0x0F]);
        master.write_all(&[0xAA]).await?;
        reply_started.send(()).unwrap();
        cancelled_reply.await?;
        master.write_all(&[0xBB]).await?;

        master.read_exact(&mut query).await?;
        assert_eq!(query, [0x5A, 0xA5, 0x0F]);
        master.write_all(&[0x34, 0x12]).await?;
        Ok::<_, anyhow::Error>(master)
    });

    let mut session = CustomSerial.session(&channel, &channel.devices[0]);
    let mut frames = observe_frames(session.as_mut());
    let register = tag("byte:0", DataType::UInt16);
    let points = [&register];
    timeout(Duration::from_secs(3), async {
        session.connect().await?;
        {
            let read = session.read_batch(&points);
            tokio::select! {
                started = partial_reply => started?,
                _ = read => panic!("缺少一个字节时查询不应完成"),
            }
        }
        cancelled.send(()).unwrap();
        assert!(!session.connected());
        assert_eq!(
            frames.try_recv()?,
            (FrameDirection::Tx, vec![0x5A, 0xA5, 0x0F])
        );
        assert!(frames.is_empty());
        session.connect().await?;
        let readings = session.read_batch(&points).await?;
        assert_eq!(readings[0].as_ref().unwrap().value, Value::UInt16(0x1234));
        assert_eq!(
            frames.try_recv()?,
            (FrameDirection::Tx, vec![0x5A, 0xA5, 0x0F])
        );
        assert_eq!(frames.try_recv()?, (FrameDirection::Rx, vec![0x34, 0x12]));
        assert!(frames.is_empty());
        fixture.await??;
        Ok(())
    })
    .await?
}
