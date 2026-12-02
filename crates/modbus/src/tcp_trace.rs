use super::FrameObserverSlot;
use std::{
    fmt,
    io::{self, IoSlice},
    pin::Pin,
    task::{Context, Poll, ready},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};
use wirehub_core::FrameDirection;

// MBAP 的前 6 字节给出后续长度，含 Unit ID 和 PDU。标准 TCP ADU 最多 260 字节。
const LENGTH_PREFIX_BYTES: usize = 6;
const MAX_FRAME_BYTES: usize = 260;

pub(super) struct TracedTcp {
    stream: TcpStream,
    trace: FrameObserverSlot,
    transmitted: FrameAssembler,
    received: FrameAssembler,
}

impl TracedTcp {
    pub(super) fn new(stream: TcpStream, trace: FrameObserverSlot) -> Self {
        Self {
            stream,
            trace,
            transmitted: FrameAssembler::default(),
            received: FrameAssembler::default(),
        }
    }

    fn observe(&mut self, direction: FrameDirection, bytes: &[u8]) {
        let assembler = match direction {
            FrameDirection::Tx => &mut self.transmitted,
            FrameDirection::Rx => &mut self.received,
        };
        // The observer may be replaced while the socket stays open. Release its lock before calling it.
        let observer = self.trace.get();
        assembler.push(bytes, |frame| {
            if let Some(observer) = &observer {
                observer(direction, frame);
            }
        });
    }
}

impl fmt::Debug for TracedTcp {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TracedTcp")
            .field("stream", &self.stream)
            .finish_non_exhaustive()
    }
}

impl AsyncRead for TracedTcp {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let already_filled = buffer.filled().len();
        ready!(Pin::new(&mut self.stream).poll_read(cx, buffer))?;
        self.observe(FrameDirection::Rx, &buffer.filled()[already_filled..]);
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for TracedTcp {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = ready!(Pin::new(&mut self.stream).poll_write(cx, bytes))?;
        self.observe(FrameDirection::Tx, &bytes[..written]);
        Poll::Ready(Ok(written))
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffers: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let written = ready!(Pin::new(&mut self.stream).poll_write_vectored(cx, buffers))?;
        let mut unobserved = written;
        for buffer in buffers {
            if unobserved == 0 {
                break;
            }
            let confirmed = unobserved.min(buffer.len());
            self.observe(FrameDirection::Tx, &buffer[..confirmed]);
            unobserved -= confirmed;
        }
        Poll::Ready(Ok(written))
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

enum ParseState {
    Header,
    Frame(usize),
    Disabled,
}

struct FrameAssembler {
    buffer: [u8; MAX_FRAME_BYTES],
    filled: usize,
    state: ParseState,
}

impl Default for FrameAssembler {
    fn default() -> Self {
        Self {
            buffer: [0; MAX_FRAME_BYTES],
            filled: 0,
            state: ParseState::Header,
        }
    }
}

impl FrameAssembler {
    fn push(&mut self, mut bytes: &[u8], mut on_frame: impl FnMut(&[u8])) {
        while !bytes.is_empty() {
            let target = match self.state {
                ParseState::Header => LENGTH_PREFIX_BYTES,
                ParseState::Frame(length) => length,
                ParseState::Disabled => return,
            };
            let consumed = (target - self.filled).min(bytes.len());
            let end = self.filled + consumed;
            self.buffer[self.filled..end].copy_from_slice(&bytes[..consumed]);
            self.filled = end;
            bytes = &bytes[consumed..];
            if end != target {
                return;
            }
            if matches!(self.state, ParseState::Header) {
                let body_length = usize::from(u16::from_be_bytes([self.buffer[4], self.buffer[5]]));
                let frame_length = LENGTH_PREFIX_BYTES + body_length;
                if self.buffer[2..4] != [0, 0] || body_length < 2 || frame_length > MAX_FRAME_BYTES
                {
                    // The frame boundary is unknown. Disable only this direction until reconnect;
                    // the protocol codec still receives exactly the same bytes.
                    self.state = ParseState::Disabled;
                    return;
                }
                self.state = ParseState::Frame(frame_length);
            } else {
                on_frame(&self.buffer[..target]);
                self.state = ParseState::Header;
                self.filled = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModbusTcp;
    use anyhow::Result;
    use std::time::Duration;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        runtime::Handle,
        time::{sleep, timeout},
    };
    use wirehub_core::{
        Access, Acquisition, Channel, DataType, Device, DriverRegistry, FrameDirection, Project,
        ScanMode, Tag, TagGroup, Value,
    };

    #[test]
    fn complete_mbap_frames_survive_splits_and_coalescing() {
        let first = [0, 1, 0, 0, 0, 2, 7, 1];
        let second = [0, 2, 0, 0, 0, 3, 7, 2, 5];
        let mut assembler = FrameAssembler::default();
        let mut frames = Vec::new();
        let mut capture = |frame: &[u8]| frames.push(frame.to_vec());

        assembler.push(&first[..4], &mut capture);
        assembler.push(&first[4..7], &mut capture);
        assembler.push(&[&first[7..], &second[..]].concat(), &mut capture);
        assert_eq!(frames, [first.to_vec(), second.to_vec()]);
    }

    #[test]
    fn invalid_length_disables_just_that_assembler() {
        let mut maximum = [0; 260];
        maximum[5] = 254;
        let invalid = [0, 1, 0, 0, 0, 255];
        let mut assembler = FrameAssembler::default();
        let mut frames = Vec::new();
        let mut capture = |frame: &[u8]| frames.push(frame.to_vec());

        assembler.push(&maximum, &mut capture);
        assembler.push(&invalid, &mut capture);
        assembler.push(&maximum, &mut capture);
        assert_eq!(frames, [maximum.to_vec()]);
    }

    #[tokio::test]
    async fn live_capture_records_actual_request_and_fragmented_reply_when_enabled() -> Result<()> {
        timeout(Duration::from_secs(5), async {
            const DEVICE_ID: &str = "loopback";
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let tag = Tag::new(
                "寄存器".into(),
                "holding:0".into(),
                DataType::UInt16,
                Access::ReadOnly,
            );
            let tag_id = tag.id.clone();
            let device = Device {
                id: DEVICE_ID.into(),
                name: "本地测试设备".into(),
                address: listener.local_addr()?.to_string(),
                parameters: [("unit_id".into(), 7.into())].into(),
                scan_ms: 100,
                scan_mode: ScanMode::DemandOnly,
                groups: vec![TagGroup {
                    name: "寄存器".into(),
                    tags: vec![tag],
                }],
            };
            let channel = Channel {
                name: "Modbus TCP 回环".into(),
                driver: "modbus-tcp".into(),
                parameters: Default::default(),
                timeout_ms: 1000,
                reconnect_ms: 100,
                offline_backoff: None,
                devices: vec![device],
            };
            let mut project = Project::empty("Modbus TCP 回环");
            project.channels.push(channel);
            let mut registry = DriverRegistry::default();
            registry.register(ModbusTcp)?;
            let server = tokio::spawn(async move {
                let (mut connection, _) = listener.accept().await?;
                let mut exchanges = Vec::new();
                for _ in 0..3 {
                    let mut request = [0; 12];
                    connection.read_exact(&mut request).await?;
                    assert_eq!(&request[2..], &[0, 0, 0, 6, 7, 3, 0, 0, 0, 1]);
                    let reply = [request[0], request[1], 0, 0, 0, 5, 7, 3, 2, 0x12, 0x34];
                    connection.write_all(&reply[..5]).await?;
                    sleep(Duration::from_millis(20)).await;
                    connection.write_all(&reply[5..]).await?;
                    exchanges.push((request, reply));
                }
                Ok::<_, std::io::Error>(exchanges)
            });
            let acquisition = Acquisition::start(&Handle::current(), &project, &registry)?;
            while !acquisition.snapshot(DEVICE_ID).unwrap().connected {
                sleep(Duration::from_millis(5)).await;
            }
            let diagnostics = || acquisition.io_diagnostics(DEVICE_ID).unwrap();
            assert!(diagnostics().supports_frames());
            assert!(!diagnostics().is_capturing_frames());
            acquisition.refresh(DEVICE_ID)?.await??;
            assert!(diagnostics().frames().is_empty());

            acquisition.set_frame_capture(DEVICE_ID, true)?;
            acquisition.refresh(DEVICE_ID)?.await??;
            acquisition.set_frame_capture(DEVICE_ID, false)?;
            acquisition.refresh(DEVICE_ID)?.await??;
            let sample = acquisition.access().sample(DEVICE_ID, &tag_id).unwrap();
            assert_eq!(sample.value, Some(Value::UInt16(0x1234)));

            let exchanges = server.await??;
            let (request, reply) = exchanges[1];
            let diagnostics = diagnostics();
            let frames = diagnostics.frames();
            assert_eq!(frames.len(), 2);
            assert_eq!(frames[0].direction, FrameDirection::Tx);
            assert_eq!(frames[0].frame_bytes, request.len());
            assert_eq!(frames[0].preview(), request);
            assert_eq!(frames[1].direction, FrameDirection::Rx);
            assert_eq!(frames[1].frame_bytes, reply.len());
            assert_eq!(frames[1].preview(), reply);
            Ok::<_, anyhow::Error>(())
        })
        .await?
    }
}
