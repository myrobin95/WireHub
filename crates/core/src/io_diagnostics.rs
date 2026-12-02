use crate::FrameDirection;
use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, SystemTime},
};

pub const MAX_IO_EVENTS: usize = 128;
pub const MAX_FRAME_PREVIEW: usize = 48;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireFrame {
    pub recorded_at: SystemTime,
    pub direction: FrameDirection,
    pub frame_bytes: usize,
    preview: [u8; MAX_FRAME_PREVIEW],
}

impl WireFrame {
    pub fn preview(&self) -> &[u8] {
        &self.preview[..self.frame_bytes.min(MAX_FRAME_PREVIEW)]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IoKind {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IoOrigin {
    Periodic,
    Manual,
    SingleWrite,
    BatchWrite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IoOutcome {
    Completed,
    Rejected,
    TimedOut,
    InvalidReply,
    Failed,
}

/// One completed driver call. No addresses, payloads, or driver error strings are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IoEvent {
    pub finished_at: SystemTime,
    pub kind: IoKind,
    pub origin: IoOrigin,
    pub outcome: IoOutcome,
    pub requested_points: usize,
    pub elapsed: Duration,
}

impl IoEvent {
    pub(crate) fn new(
        origin: IoOrigin,
        outcome: IoOutcome,
        requested_points: usize,
        elapsed: Duration,
    ) -> Self {
        Self {
            finished_at: SystemTime::now(),
            kind: match origin {
                IoOrigin::Periodic | IoOrigin::Manual => IoKind::Read,
                IoOrigin::SingleWrite | IoOrigin::BatchWrite => IoKind::Write,
            },
            origin,
            outcome,
            requested_points,
            elapsed,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct IoTotals {
    pub completed: u64,
    pub rejected: u64,
    pub timeouts: u64,
    pub invalid_replies: u64,
    pub failed: u64,
    pub last: Option<Duration>,
    pub max: Duration,
    attempts: u64,
    total: Duration,
}

impl IoTotals {
    pub fn mean_ms(&self) -> Option<f64> {
        (self.attempts > 0).then(|| self.total.as_secs_f64() * 1000. / self.attempts as f64)
    }

    fn record(&mut self, event: IoEvent) {
        let outcome_count = match event.outcome {
            IoOutcome::Completed => &mut self.completed,
            IoOutcome::Rejected => &mut self.rejected,
            IoOutcome::TimedOut => &mut self.timeouts,
            IoOutcome::InvalidReply => &mut self.invalid_replies,
            IoOutcome::Failed => &mut self.failed,
        };
        *outcome_count = outcome_count.saturating_add(1);
        self.attempts = self.attempts.saturating_add(1);
        self.total = self.total.saturating_add(event.elapsed);
        self.last = Some(event.elapsed);
        self.max = self.max.max(event.elapsed);
    }
}

#[derive(Clone, Debug, Default)]
pub struct DeviceIoDiagnostics {
    pub reads: IoTotals,
    pub writes: IoTotals,
    pub read_good_points: u64,
    pub read_uncertain_points: u64,
    pub read_bad_points: u64,
    pub notification_points: u64,
    pub(crate) capturing: bool,
    pub(crate) frames_supported: bool,
    pub(crate) capturing_frames: bool,
    history: Arc<VecDeque<IoEvent>>,
    frames: Arc<VecDeque<WireFrame>>,
}

impl DeviceIoDiagnostics {
    pub fn is_capturing(&self) -> bool {
        self.capturing
    }

    pub fn supports_frames(&self) -> bool {
        self.frames_supported
    }

    pub fn is_capturing_frames(&self) -> bool {
        self.capturing_frames
    }

    pub fn frames(&self) -> &VecDeque<WireFrame> {
        &self.frames
    }

    pub(crate) fn record_frame(&mut self, direction: FrameDirection, bytes: &[u8]) {
        let mut preview = [0; MAX_FRAME_PREVIEW];
        let preview_len = bytes.len().min(preview.len());
        preview[..preview_len].copy_from_slice(&bytes[..preview_len]);
        let frames = Arc::make_mut(&mut self.frames);
        if frames.len() == MAX_IO_EVENTS {
            frames.pop_front();
        }
        frames.push_back(WireFrame {
            recorded_at: SystemTime::now(),
            direction,
            frame_bytes: bytes.len(),
            preview,
        });
    }

    /// Returns the captured calls in completion order, oldest first.
    pub fn events(&self) -> &VecDeque<IoEvent> {
        &self.history
    }

    pub(crate) fn record(&mut self, event: IoEvent) {
        let totals = match event.kind {
            IoKind::Read => &mut self.reads,
            IoKind::Write => &mut self.writes,
        };
        totals.record(event);
        if self.capturing {
            let history = Arc::make_mut(&mut self.history);
            if history.len() == MAX_IO_EVENTS {
                history.pop_front();
            }
            history.push_back(event);
        }
    }
}
