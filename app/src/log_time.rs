use chrono::{DateTime, Local, TimeZone, Utc};
use std::{fmt, time::SystemTime};
use tracing_subscriber::fmt::{format::Writer, time::FormatTime};

const CLOCK_FORMAT: &str = "%H:%M:%S%.3f";
const TIMESTAMP_FORMAT: &str = "%Y-%m-%d %H:%M:%S%.3f %:z";

/// Compact local clock for the workbench log panel.
pub fn local_clock(time: SystemTime) -> String {
    format_at(time, &Local, CLOCK_FORMAT)
}

/// A copied log remains unambiguous across time zones and daylight-saving transitions.
pub fn local_timestamp(time: SystemTime) -> String {
    format_at(time, &Local, TIMESTAMP_FORMAT)
}

fn format_at<Tz: TimeZone>(time: SystemTime, zone: &Tz, format: &str) -> String
where
    Tz::Offset: fmt::Display,
{
    DateTime::<Utc>::from(time)
        .with_timezone(zone)
        .format(format)
        .to_string()
}

pub struct LocalLogTimer;

impl FormatTime for LocalLogTimer {
    fn format_time(&self, writer: &mut Writer<'_>) -> fmt::Result {
        writer.write_str(&local_timestamp(SystemTime::now()))
    }
}

#[cfg(test)]
mod tests {
    use super::{CLOCK_FORMAT, TIMESTAMP_FORMAT, format_at};
    use chrono::FixedOffset;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn local_logs_keep_milliseconds_date_and_offset_across_midnight() {
        let time = UNIX_EPOCH + Duration::from_millis(16 * 3_600_000 + 123);
        let zone = FixedOffset::east_opt(8 * 3600).unwrap();
        assert_eq!(format_at(time, &zone, CLOCK_FORMAT), "00:00:00.123");
        assert_eq!(
            format_at(time, &zone, TIMESTAMP_FORMAT),
            "1970-01-02 00:00:00.123 +08:00"
        );
        let zone = FixedOffset::west_opt(30 * 60).unwrap();
        assert_eq!(
            format_at(UNIX_EPOCH, &zone, TIMESTAMP_FORMAT),
            "1969-12-31 23:30:00.000 -00:30"
        );
    }
}
