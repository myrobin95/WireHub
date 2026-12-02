use std::sync::Arc;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wirehub_core::{Access, Channel, DataType, Device, DriverSession, FrameDirection, Tag};

pub fn channel(driver: &str, address: &str) -> Channel {
    Channel {
        name: driver.into(),
        driver: driver.into(),
        parameters: Default::default(),
        timeout_ms: 100,
        reconnect_ms: 50,
        offline_backoff: None,
        devices: vec![Device {
            id: "custom-device".into(),
            name: "回环设备".into(),
            address: address.into(),
            parameters: [
                ("request_hex".into(), "5a A5\t 0F".into()),
                ("response_bytes".into(), 9.into()),
            ]
            .into(),
            scan_ms: 100,
            scan_mode: Default::default(),
            groups: Vec::new(),
        }],
    }
}

pub fn tag(address: &str, kind: DataType) -> Tag {
    Tag::new(address.into(), address.into(), kind, Access::ReadOnly)
}

pub fn observe_frames(
    session: &mut dyn DriverSession,
) -> UnboundedReceiver<(FrameDirection, Vec<u8>)> {
    let (send, frames) = unbounded_channel();
    assert!(
        session.set_frame_observer(Arc::new(move |direction, bytes| {
            send.send((direction, bytes.to_vec())).unwrap();
        }))
    );
    frames
}
