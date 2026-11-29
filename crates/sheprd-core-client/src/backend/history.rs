use sheprd_terminal::{MAX_SCROLLBACK_CELLS, MAX_SCROLLBACK_LINES};
use std::time::{Duration, Instant};

const MAX_REPLAY_LINES: usize = 10_000;
const MAX_REPLAY_CELLS: usize = 2_000_000;
pub(super) const FIRST_PAINT_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) fn rows(requested: u32, local: usize, width: u16) -> u32 {
    let width = usize::from(width);
    let bounded = (requested as usize)
        .min(local)
        .min(MAX_SCROLLBACK_LINES)
        .min(MAX_SCROLLBACK_CELLS / width)
        .min(MAX_REPLAY_LINES)
        .min(MAX_REPLAY_CELLS / width);
    bounded as u32
}

pub(crate) struct FirstPaint {
    pub(super) retry: bool,
    pub(super) deadline: Instant,
}

impl FirstPaint {
    pub(crate) fn expired(&self, now: Instant) -> bool {
        now >= self.deadline
    }

    pub(crate) fn new(now: Instant, retry: bool) -> Self {
        Self {
            retry,
            deadline: now + FIRST_PAINT_TIMEOUT,
        }
    }
}
