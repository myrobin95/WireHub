use serde::{Serialize, Serializer};
use std::{
    io::{self, Write},
    time::{SystemTime, UNIX_EPOCH},
};
use wirehub_core::{DataType, Quality, Sample, StatusCode, Value};

use crate::PublishPoint;

#[derive(Serialize)]
struct SamplePayload<'a> {
    schema_version: u32,
    device_id: &'a str,
    tag_id: &'a str,
    data_type: DataType,
    value: Option<SampleValue<'a>>,
    quality: Quality,
    status: &'static str,
    source_timestamp_unix_ms: Option<i128>,
    server_timestamp_unix_ms: i128,
}

pub(super) fn encode(
    point: &PublishPoint,
    sample: &Sample,
    payload_limit: usize,
) -> Option<Vec<u8>> {
    let payload = SamplePayload {
        schema_version: 1,
        device_id: &point.device_id,
        tag_id: &point.tag_id,
        data_type: point.data_type,
        value: sample.value.as_ref().map(SampleValue),
        quality: sample.quality,
        status: match sample.status {
            StatusCode::Waiting => "Waiting",
            StatusCode::Ok => "Ok",
            StatusCode::CommunicationError => "CommunicationError",
            StatusCode::InvalidData => "InvalidData",
            StatusCode::DeviceError => "DeviceError",
            StatusCode::Stopped => "Stopped",
        },
        source_timestamp_unix_ms: sample.source_timestamp.map(unix_milliseconds),
        server_timestamp_unix_ms: unix_milliseconds(sample.server_timestamp),
    };
    let mut output = PayloadBuffer {
        bytes: Vec::new(),
        limit: payload_limit,
    };
    serde_json::to_writer(&mut output, &payload).ok()?;
    Some(output.bytes)
}

fn unix_milliseconds(timestamp: SystemTime) -> i128 {
    let unix_nanoseconds = match timestamp.duration_since(UNIX_EPOCH) {
        Ok(elapsed) => elapsed.as_nanos() as i128,
        Err(before_epoch) => -(before_epoch.duration().as_nanos() as i128),
    };
    unix_nanoseconds.div_euclid(1_000_000)
}

struct SampleValue<'a>(&'a Value);

impl Serialize for SampleValue<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Bool(value) => serializer.serialize_bool(*value),
            Value::Int16(value) => serializer.serialize_i16(*value),
            Value::UInt16(value) => serializer.serialize_u16(*value),
            Value::Int32(value) => serializer.serialize_i32(*value),
            Value::UInt32(value) => serializer.serialize_u32(*value),
            // JSON readers that use IEEE 754 doubles can round 64-bit integers.
            Value::Int64(value) => serializer.collect_str(value),
            Value::UInt64(value) => serializer.collect_str(value),
            Value::Float(value) => serializer.serialize_f32(*value),
            Value::Double(value) => serializer.serialize_f64(*value),
            Value::String(value) => serializer.serialize_str(value),
            Value::ByteArray(value) => value.serialize(serializer),
        }
    }
}

struct PayloadBuffer {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for PayloadBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::other("MQTT 消息超出报文大小限制"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn payload_keeps_full_width_integer_and_qualifies_the_last_value() {
        let point = point(DataType::UInt64);
        let mut sample = sample(Value::UInt64(u64::MAX));
        sample.status = StatusCode::CommunicationError;
        sample.quality = Quality::Bad;
        sample.source_timestamp = Some(UNIX_EPOCH - Duration::from_micros(500));

        let encoded = encode(&point, &sample, 1024).unwrap();
        let packet: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(packet["value"], "18446744073709551615");
        assert_eq!(packet["quality"], "Bad");
        assert_eq!(packet["status"], "CommunicationError");
        assert_eq!(packet["source_timestamp_unix_ms"], -1);
        assert_eq!(packet["server_timestamp_unix_ms"], 1234);
        assert!(packet.get("diagnostic").is_none());
    }

    #[test]
    fn oversized_payload_is_skipped_without_a_partial_packet() {
        let point = point(DataType::String);
        let sample = sample(Value::String("\n".repeat(512)));

        assert!(encode(&point, &sample, 1024).is_none());
        let encoded = encode(&point, &sample, 2048).unwrap();
        let packet: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(packet["value"], "\n".repeat(512));
        assert!(packet.get("source_timestamp_unix_ms").unwrap().is_null());
    }

    fn point(data_type: DataType) -> PublishPoint {
        PublishPoint {
            device_id: "device".into(),
            tag_id: "tag".into(),
            data_type,
            topic: "wirehub/v1/device/tag".into(),
        }
    }

    fn sample(value: Value) -> Sample {
        Sample {
            value: Some(value),
            raw_value: None,
            quality: Quality::Good,
            status: StatusCode::Ok,
            source_timestamp: None,
            server_timestamp: UNIX_EPOCH + Duration::from_millis(1234),
            diagnostic: Some("设备诊断仅保留在本地".into()),
        }
    }
}
