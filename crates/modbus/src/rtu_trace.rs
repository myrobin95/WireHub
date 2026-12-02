use crc::{CRC_16_MODBUS, Crc};
use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, ready},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_serial::SerialStream;
use wirehub_core::{FrameDirection, FrameObserver};

const MAX_ADU_BYTES: usize = 256;
const RECEIVE_WINDOW_BYTES: usize = 2 * MAX_ADU_BYTES;
const MODBUS_CRC: Crc<u16> = Crc::<u16>::new(&CRC_16_MODBUS);

/// One slot per serial port. The bus lock owns the slot for a single request and reply.
#[derive(Clone, Default)]
pub(super) struct SerialTrace(Arc<Mutex<Option<ExchangeTrace>>>);

impl SerialTrace {
    pub(super) fn begin(&self, unit: u8, observer: Option<FrameObserver>) -> TraceGuard<'_> {
        *self.active() = observer.map(|observer| ExchangeTrace::new(unit, observer));
        TraceGuard {
            trace: self,
            accepted: false,
        }
    }

    fn active(&self) -> MutexGuard<'_, Option<ExchangeTrace>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wrote(&self, bytes: &[u8]) {
        if let Some(exchange) = self.active().as_mut() {
            exchange.append_request(bytes);
        }
    }

    fn flushed(&self) {
        let sent = self
            .active()
            .as_mut()
            .and_then(ExchangeTrace::finish_request);
        // Invoke the observer without the trace mutex held.
        if let Some((observer, frame, length)) = sent {
            observer(FrameDirection::Tx, &frame[..length]);
        }
    }

    fn received(&self, bytes: &[u8]) {
        if let Some(exchange) = self.active().as_mut() {
            exchange.append_response(bytes);
        }
    }
}

pub(super) struct TraceGuard<'a> {
    trace: &'a SerialTrace,
    accepted: bool,
}

impl TraceGuard<'_> {
    pub(super) fn accept_response(&mut self) {
        self.accepted = true;
    }
}

impl Drop for TraceGuard<'_> {
    fn drop(&mut self) {
        let exchange = self.trace.active().take();
        if self.accepted
            && let Some(exchange) = exchange
            && let Some(frame) = exchange.response()
        {
            (exchange.observer)(FrameDirection::Rx, frame);
        }
    }
}

struct ExchangeTrace {
    unit: u8,
    observer: FrameObserver,
    request: [u8; MAX_ADU_BYTES],
    request_len: usize,
    sent_function: Option<u8>,
    received: [u8; RECEIVE_WINDOW_BYTES],
    received_len: usize,
}

type SentFrame = (FrameObserver, [u8; MAX_ADU_BYTES], usize);

impl ExchangeTrace {
    fn new(unit: u8, observer: FrameObserver) -> Self {
        Self {
            unit,
            observer,
            request: [0; MAX_ADU_BYTES],
            request_len: 0,
            sent_function: None,
            received: [0; RECEIVE_WINDOW_BYTES],
            received_len: 0,
        }
    }

    fn append_request(&mut self, bytes: &[u8]) {
        let end = self.request_len.saturating_add(bytes.len());
        if end <= MAX_ADU_BYTES {
            self.request[self.request_len..end].copy_from_slice(bytes);
        }
        // Any overflow disqualifies this ADU. Do not change the serial write itself.
        self.request_len = end;
    }

    fn finish_request(&mut self) -> Option<SentFrame> {
        if self.sent_function.is_some() || !(4..=MAX_ADU_BYTES).contains(&self.request_len) {
            return None;
        }
        let frame = &self.request[..self.request_len];
        if frame[0] != self.unit || !has_valid_crc(frame) {
            return None;
        }
        self.sent_function = Some(frame[1]);
        Some((self.observer.clone(), self.request, self.request_len))
    }

    fn append_response(&mut self, bytes: &[u8]) {
        // Keep recent bytes in case the codec skips noise before it finds a valid ADU.
        let bytes = &bytes[bytes.len().saturating_sub(RECEIVE_WINDOW_BYTES)..];
        let discard = (self.received_len + bytes.len()).saturating_sub(RECEIVE_WINDOW_BYTES);
        if discard > 0 {
            self.received.copy_within(discard..self.received_len, 0);
            self.received_len -= discard;
        }
        let end = self.received_len + bytes.len();
        self.received[self.received_len..end].copy_from_slice(bytes);
        self.received_len = end;
    }

    fn response(&self) -> Option<&[u8]> {
        let function = self.sent_function?;
        let bytes = &self.received[..self.received_len];
        // The primary codec validates the exchange first. This only locates the original
        // wire bytes for diagnostics, including the CRC that the protocol client consumes.
        bytes.iter().enumerate().find_map(|(start, &unit)| {
            if unit != self.unit {
                return None;
            }
            let tail = &bytes[start..];
            let length = response_length(tail, function)?;
            let frame = tail.get(..length)?;
            has_valid_crc(frame).then_some(frame)
        })
    }
}

fn response_length(bytes: &[u8], request_function: u8) -> Option<usize> {
    let function = *bytes.get(1)?;
    if function == (request_function | 0x80) {
        return Some(5);
    }
    if function != request_function {
        return None;
    }
    // Read ADUs use a one-byte data length. Supported write responses echo four data bytes.
    match function {
        1..=4 => {
            let length = 5 + usize::from(*bytes.get(2)?);
            (length <= MAX_ADU_BYTES).then_some(length)
        }
        5 | 6 | 16 => Some(8),
        _ => None,
    }
}

fn has_valid_crc(frame: &[u8]) -> bool {
    let (content, crc) = frame.split_at(frame.len() - 2);
    MODBUS_CRC.checksum(content).to_le_bytes() == crc
}

pub(super) struct TracedSerial {
    stream: SerialStream,
    trace: SerialTrace,
}

impl TracedSerial {
    pub(super) fn new(stream: SerialStream, trace: SerialTrace) -> Self {
        Self { stream, trace }
    }
}

impl AsyncRead for TracedSerial {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let start = buffer.filled().len();
        ready!(Pin::new(&mut self.stream).poll_read(cx, buffer))?;
        self.trace.received(&buffer.filled()[start..]);
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for TracedSerial {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = ready!(Pin::new(&mut self.stream).poll_write(cx, bytes))?;
        self.trace.wrote(&bytes[..written]);
        Poll::Ready(Ok(written))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(Pin::new(&mut self.stream).poll_flush(cx))?;
        self.trace.flushed();
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reports_a_complete_matching_response_when_the_exchange_accepts_it() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = events.clone();
        let observer: FrameObserver = Arc::new(move |direction, frame| {
            captured.lock().unwrap().push((direction, frame.to_vec()));
        });
        let trace = SerialTrace::default();
        let request = [1, 3, 0, 0, 0, 1, 0x84, 0x0a];
        let response = [1, 3, 2, 0, 0x64, 0xb9, 0xaf];
        {
            let _cancelled = trace.begin(1, Some(observer.clone()));
            trace.wrote(&request[..3]);
            trace.wrote(&request[3..]);
            trace.flushed();
            trace.received(&response[..5]);
        }
        {
            let mut accepted = trace.begin(1, Some(observer.clone()));
            trace.wrote(&request);
            trace.flushed();
            trace.received(&[0xff; 600]);
            let mut bad_crc = response;
            bad_crc[6] ^= 1;
            trace.received(&bad_crc);
            trace.received(&response[..4]);
            trace.received(&response[4..]);
            accepted.accept_response();
        }
        let captured = events.lock().unwrap();
        assert_eq!(
            *captured,
            [
                (FrameDirection::Tx, request.to_vec()),
                (FrameDirection::Tx, request.to_vec()),
                (FrameDirection::Rx, response.to_vec()),
            ]
        );
    }
}
