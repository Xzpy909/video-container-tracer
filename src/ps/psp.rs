//! What is special in program streams of the PSP.

use crate::frames::Frame;

/// The PSP shows 30000 pictures in 1001 seconds, in units of 1/90000 seconds.
const PICTURE: u64 = 3003;

/// The times of pictures. The file has them only for one in every half second or so.
#[derive(Default)]
pub(super) struct SteadyClock {
    /// When the last picture was decoded.
    last: Option<u64>,
    /// The longest time between decoding and showing a picture. If this is more than one
    /// picture, the order in which they are shown is another one.
    delay: u64,
}

impl SteadyClock {
    /// A clock for another place in the same video.
    pub fn restarted(&self) -> SteadyClock {
        SteadyClock {
            last: None,
            delay: self.delay,
        }
    }

    /// Completes the times of the next picture.
    pub fn complete(&mut self, frame: &mut Frame) {
        if let Some(shown) = frame.presentation {
            let decoded = frame.decoding.unwrap_or(shown);
            self.delay = self.delay.max(shown.saturating_sub(decoded));
            self.last = Some(decoded);
            return;
        }
        self.last = self.last.map(|last| last + PICTURE);
        if self.delay <= PICTURE {
            frame.presentation = self.last.map(|last| last + self.delay);
        }
        frame.decoding = self.last;
    }
}
