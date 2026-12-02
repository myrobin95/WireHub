use super::rtu_trace::{SerialTrace, TracedSerial};
use anyhow::{Context as _, Result, ensure};
use std::{
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, Weak},
    time::Duration,
};
use tokio::{
    sync::Mutex as AsyncMutex,
    time::{Instant, sleep_until, timeout},
};
use tokio_modbus::{Slave, client::Context, prelude::SlaveContext};
use tokio_serial::{
    ClearBuffer, DataBits, FlowControl, Parity, SerialPort, SerialStream, StopBits,
};
use wirehub_core::{Channel, Device, FrameObserver};

pub(super) type Exchange<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Framing {
    port: String,
    baud_rate: u32,
    parity: Parity,
    stop_bits: StopBits,
}

impl Framing {
    pub(super) fn parse(device: &Device) -> Result<Self> {
        let baud_rate = device
            .parameters
            .get("baud_rate")
            .map_or(Some(19_200), |value| value.as_u64())
            .context("波特率必须为整数")?;
        ensure!(
            (1_200..=230_400).contains(&baud_rate),
            "波特率须为 1200 到 230400"
        );
        let parity = match device.parameters.get("parity").map(|value| value.as_str()) {
            None | Some(Some("even")) => Parity::Even,
            Some(Some("odd")) => Parity::Odd,
            Some(Some("none")) => Parity::None,
            _ => anyhow::bail!("校验位填写 even、odd 或 none"),
        };
        let stop_bits = match device
            .parameters
            .get("stop_bits")
            .map(|value| value.as_u64())
        {
            None | Some(Some(1)) => StopBits::One,
            Some(Some(2)) => StopBits::Two,
            _ => anyhow::bail!("停止位填写 1 或 2"),
        };
        Ok(Self {
            port: port_name(&device.address)?,
            baud_rate: baud_rate as u32,
            parity,
            stop_bits,
        })
    }

    pub(super) fn response_timeout(channel: &Channel, device: &Device) -> Result<Duration> {
        let milliseconds = device
            .parameters
            .get("response_timeout_ms")
            .map_or(Some(channel.timeout_ms.min(250)), |value| value.as_u64())
            .context("串口应答超时必须为毫秒整数")?;
        ensure!(
            (10..=channel.timeout_ms).contains(&milliseconds),
            "串口应答超时须为 10 ms 至通道超时"
        );
        Ok(Duration::from_millis(milliseconds))
    }

    pub(super) fn name(&self) -> &str {
        &self.port
    }

    fn open(&self, trace: SerialTrace) -> Result<Context> {
        #[cfg(windows)]
        let path = format!(r"\\.\{}", self.port);
        #[cfg(not(windows))]
        let path = self.port.clone();
        let builder = tokio_serial::new(path, self.baud_rate)
            .data_bits(DataBits::Eight)
            .parity(self.parity)
            .stop_bits(self.stop_bits)
            .flow_control(FlowControl::None);
        let stream =
            SerialStream::open(&builder).with_context(|| format!("无法打开串口 {}", self.port))?;
        // A new context starts with a clean receive buffer after a failed or cancelled exchange.
        stream
            .clear(ClearBuffer::Input)
            .context("无法清理串口接收缓冲区")?;
        Ok(tokio_modbus::client::rtu::attach_slave(
            TracedSerial::new(stream, trace),
            Slave(1),
        ))
    }

    fn inter_frame_gap(&self) -> Duration {
        // Modbus Serial Line V1.02 uses 3.5 character times through 19200 baud and
        // recommends a fixed 1.75 ms at higher rates.
        if self.baud_rate > 19_200 {
            return Duration::from_micros(1_750);
        }
        let character_bits = 9
            + u64::from(self.parity != Parity::None)
            + match self.stop_bits {
                StopBits::One => 1,
                StopBits::Two => 2,
            };
        Duration::from_micros((character_bits * 3_500_000).div_ceil(u64::from(self.baud_rate)))
    }
}

#[cfg(windows)]
fn port_name(address: &str) -> Result<String> {
    let normalized = address.trim().to_ascii_uppercase();
    let port = normalized.strip_prefix(r"\\.\").unwrap_or(&normalized);
    let number = port
        .strip_prefix("COM")
        .context("串口地址应填写 COM 号，例如 COM3")?;
    ensure!(
        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()),
        "COM 号应为正整数"
    );
    let number: u16 = number.parse().context("COM 号应为正整数")?;
    ensure!(number != 0, "COM 号应为正整数");
    Ok(format!("COM{number}"))
}

#[cfg(not(windows))]
fn port_name(address: &str) -> Result<String> {
    ensure!(
        std::path::Path::new(address).is_absolute(),
        "串口地址应为绝对路径"
    );
    Ok(std::fs::canonicalize(address)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| address.to_owned()))
}

#[derive(Default)]
pub(super) struct BusRegistry {
    ports: Mutex<BTreeMap<String, BusEntry>>,
}

struct BusEntry {
    bus: Weak<Bus>,
    // Retain the quiet period across reconnects even when the last port handle has closed.
    quiet_until: Arc<Mutex<Instant>>,
}

impl BusRegistry {
    pub(super) fn lease(&self, framing: &Framing) -> Result<Arc<Bus>> {
        let mut ports = lock(&self.ports);
        let now = Instant::now();
        ports.retain(|_, entry| entry.bus.strong_count() > 0 || *lock(&entry.quiet_until) > now);
        let entry = ports
            .entry(framing.name().to_owned())
            .or_insert_with(|| BusEntry {
                bus: Weak::new(),
                quiet_until: Arc::new(Mutex::new(now)),
            });
        if let Some(bus) = entry.bus.upgrade() {
            ensure!(
                bus.framing == *framing,
                "同一串口的波特率、校验位和停止位必须一致"
            );
            return Ok(bus);
        }
        let bus = Arc::new(Bus {
            framing: framing.clone(),
            quiet_until: entry.quiet_until.clone(),
            context: AsyncMutex::new(None),
            trace: SerialTrace::default(),
        });
        entry.bus = Arc::downgrade(&bus);
        Ok(bus)
    }
}

pub(super) struct Bus {
    framing: Framing,
    quiet_until: Arc<Mutex<Instant>>,
    context: AsyncMutex<Option<Context>>,
    trace: SerialTrace,
}

impl Bus {
    pub(super) async fn open(&self) -> Result<()> {
        let mut context = self.context.lock().await;
        if context.is_none() {
            self.wait_until_quiet().await;
            *context = Some(self.framing.open(self.trace.clone())?);
        }
        Ok(())
    }

    pub(super) async fn exchange<T>(
        &self,
        unit: u8,
        response_timeout: Duration,
        observer: Option<FrameObserver>,
        operation: impl for<'a> FnOnce(&'a mut Context) -> Exchange<'a, T>,
    ) -> Result<T> {
        let mut shared = self.context.lock().await;
        self.wait_until_quiet().await;
        if shared.is_none() {
            *shared = Some(self.framing.open(self.trace.clone())?);
        }
        // Losing the future at a timeout drops the transaction and its unfinished context
        // before releasing the port lock.
        let mut transaction = Transaction {
            context: &mut shared,
            quiet_until: &self.quiet_until,
            gap: self.framing.inter_frame_gap(),
            recovery: response_timeout,
            completed: false,
        };
        let context = transaction
            .context
            .as_mut()
            .expect("serial port was opened");
        context.set_slave(Slave(unit));
        // Install a fresh observer while this exchange owns the bus. Its guard clears all
        // captured bytes before the port can be used by another unit, including cancellation.
        let mut trace = self.trace.begin(unit, observer);
        let response = timeout(response_timeout, operation(context))
            .await
            .context("Modbus RTU 串口应答超时")?;
        // A device exception is an inner response and leaves the context reusable.
        transaction.completed = response.is_ok();
        if transaction.completed {
            trace.accept_response();
        }
        response
    }

    async fn wait_until_quiet(&self) {
        let deadline = *lock(&self.quiet_until);
        if Instant::now() < deadline {
            sleep_until(deadline).await;
        }
    }
}

struct Transaction<'a> {
    context: &'a mut Option<Context>,
    quiet_until: &'a Mutex<Instant>,
    gap: Duration,
    recovery: Duration,
    completed: bool,
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if !self.completed {
            *self.context = None;
        }
        let delay = if self.completed {
            self.gap
        } else {
            self.recovery.max(self.gap)
        };
        *lock(self.quiet_until) = Instant::now() + delay;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
