use crate::DeviceRange;
use anyhow::{Context, Result, ensure};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use wirehub_core::{FrameDirection, FrameObserver};

// SLMP Reference Manual SH-080956ENG, sections 4.1–4.2 and 5.2.
const REQUEST_SUBHEADER: [u8; 2] = [0x50, 0x00];
const RESPONSE_SUBHEADER: [u8; 2] = [0xD0, 0x00];
// Local network, own station, CPU module I/O 0x03FF (little-endian), no multidrop.
const DIRECT_CPU_ROUTE: [u8; 5] = [0x00, 0xFF, 0xFF, 0x03, 0x00];
const HEADER_LEN: usize = 9;
const END_CODE_LEN: usize = 2;
const ERROR_STATION_LEN: usize = 5;
const ERROR_PAYLOAD_LEN: usize = ERROR_STATION_LEN + 4;

#[derive(Clone, Copy)]
pub(super) enum Command {
    Read,
    Write,
}

impl Command {
    fn code(self) -> u16 {
        match self {
            Self::Read => 0x0401,
            Self::Write => 0x1401,
        }
    }

    fn response_size(self, range: DeviceRange) -> usize {
        let count = usize::from(range.count);
        match self {
            Self::Write => 0,
            Self::Read if range.area.is_bit() => count.div_ceil(2),
            Self::Read => count * 2,
        }
    }
}

pub(super) enum Reply {
    Data(Vec<u8>),
    Rejected(String),
}

pub(super) async fn exchange(
    socket: &mut TcpStream,
    monitoring_timer: u16,
    command: Command,
    range: DeviceRange,
    data: &[u8],
    observer: Option<&FrameObserver>,
) -> Result<Reply> {
    let command_bytes = command.code().to_le_bytes();
    let subcommand = u16::from(range.area.is_bit()).to_le_bytes();
    // The request length counts bytes after the header, starting with the monitoring timer.
    // Classic device access uses a 3-byte little-endian address and a 1-byte device code.
    let request_length = u16::try_from(12 + data.len()).context("MC 请求帧超出长度范围")?;
    let mut frame = Vec::with_capacity(HEADER_LEN + usize::from(request_length));
    frame.extend_from_slice(&REQUEST_SUBHEADER);
    frame.extend_from_slice(&DIRECT_CPU_ROUTE);
    frame.extend_from_slice(&request_length.to_le_bytes());
    frame.extend_from_slice(&monitoring_timer.to_le_bytes());
    frame.extend_from_slice(&command_bytes);
    frame.extend_from_slice(&subcommand);
    frame.extend_from_slice(&range.start.to_le_bytes()[..3]);
    frame.push(range.area.code());
    frame.extend_from_slice(&range.count.to_le_bytes());
    frame.extend_from_slice(data);
    socket.write_all(&frame).await.context("发送 MC 请求失败")?;
    if let Some(observer) = observer {
        observer(FrameDirection::Tx, &frame);
    }

    let mut response_prefix = [0; HEADER_LEN + END_CODE_LEN];
    let (header, end_code_bytes) = response_prefix.split_at_mut(HEADER_LEN);
    socket
        .read_exact(header)
        .await
        .context("读取 MC 响应头失败")?;
    ensure!(header[..2] == RESPONSE_SUBHEADER, "MC 3E 响应子头错误");
    ensure!(header[2..7] == DIRECT_CPU_ROUTE, "MC 响应路由与请求不符");

    // The response length includes the end code. Cap it using the current request before
    // allocating or reading the body since a corrupted length can desynchronize the stream.
    let length = usize::from(u16::from_le_bytes([header[7], header[8]]));
    let expected_size = command.response_size(range);
    ensure!(
        (END_CODE_LEN..=END_CODE_LEN + expected_size.max(ERROR_PAYLOAD_LEN)).contains(&length),
        "MC 响应长度超出范围：{length}"
    );
    socket
        .read_exact(end_code_bytes)
        .await
        .context("读取 MC 结束码失败")?;
    let end_code = u16::from_le_bytes([end_code_bytes[0], end_code_bytes[1]]);
    let payload_size = length - END_CODE_LEN;

    if end_code != 0 {
        ensure!(payload_size == ERROR_PAYLOAD_LEN, "MC 错误响应长度不正确");
        let mut details = [0; ERROR_PAYLOAD_LEN];
        socket
            .read_exact(&mut details)
            .await
            .context("读取 MC 错误响应失败")?;
        // The station in the error detail can differ from the destination. The echoed
        // command and subcommand identify a complete rejection of this request.
        ensure!(
            details[ERROR_STATION_LEN..ERROR_STATION_LEN + 2] == command_bytes
                && details[ERROR_STATION_LEN + 2..] == subcommand,
            "MC 错误响应命令与请求不符"
        );
        observe_response(observer, &mut frame, &response_prefix, &details);
        return Ok(Reply::Rejected(format!(
            "MC 设备拒绝请求（结束码 0x{end_code:04X}）"
        )));
    }

    ensure!(
        payload_size == expected_size,
        "MC 响应数据长度不匹配：预期 {expected_size}，收到 {payload_size}"
    );
    let mut payload = vec![0; payload_size];
    socket
        .read_exact(&mut payload)
        .await
        .context("读取 MC 响应数据失败")?;
    if range.area.is_bit() && matches!(command, Command::Read) {
        ensure!(
            payload.iter().all(|&byte| byte & 0xEE == 0),
            "MC 位响应包含无效的四位编码"
        );
        if range.count % 2 == 1 {
            ensure!(
                payload.last().is_some_and(|byte| byte & 0x0F == 0),
                "MC 位响应的奇数点填充不为零"
            );
        }
    }
    observe_response(observer, &mut frame, &response_prefix, &payload);
    Ok(Reply::Data(payload))
}

fn observe_response(
    observer: Option<&FrameObserver>,
    request_buffer: &mut Vec<u8>,
    prefix: &[u8],
    payload: &[u8],
) {
    if let Some(observer) = observer {
        // Reuse the transmitted frame's storage once the complete response has been validated.
        request_buffer.clear();
        request_buffer.reserve(prefix.len() + payload.len());
        request_buffer.extend_from_slice(prefix);
        request_buffer.extend_from_slice(payload);
        observer(FrameDirection::Rx, request_buffer);
    }
}
