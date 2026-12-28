//! What a frame of DV says about itself (IEC 61834-2, SMPTE ST 314 and ST 370).
//!
//! A frame consists of blocks of 80 bytes. 150 of them are a sequence, which starts
//! with a header, 2 blocks of subcode and 3 blocks with details of the video. Then
//! there are 9 times a block of sound and 15 of video. DV with 50 Mbit/s has twice as
//! many sequences, and DV with 100 Mbit/s up to four times. Each 25 Mbit/s of these
//! are a channel.

use crate::VideoInfo;

pub(super) const BLOCK: usize = 80;
pub(super) const SEQUENCE: usize = 150 * BLOCK;

/// Enough of a frame for `is_start` and `System::find`.
pub(crate) const HEADER: usize = 6 * BLOCK;

/// One of the kinds of DV.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct System {
    /// 25 or 50 frames per second, instead of 30 or 60, divided by 1.001.
    pub is_50: bool,
    pub channels: usize,
    pub kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// 480 or 576 lines.
    Standard,
    /// 1080 lines.
    Interlaced,
    /// 720 lines.
    Progressive,
}

/// Whether a frame starts here. This can also be the half of a frame with 720 lines.
pub(crate) fn is_start(data: &[u8]) -> bool {
    let block = |number: usize| data.get(number * BLOCK..number * BLOCK + 3);
    // The kind of the block, then the number of the sequence and the channel, which
    // are 0, and then the number of the block among those of its kind.
    let is_like = |number: usize, kind: u8, count: u8| {
        let block = block(number);
        block.is_some_and(|id| id[0] >> 5 == kind && id[1] & 0xfb == 3 && id[2] == count)
    };
    // The first one is empty in files of old versions of QuickTime.
    let is_header = is_like(0, 0, 0) || block(0).is_some_and(|id| id[1..] == [0, 0]);
    is_header
        && is_like(1, 1, 0)
        && is_like(2, 1, 1)
        && (is_like(3, 2, 0) || is_like(4, 2, 1) || is_like(5, 2, 2))
}

/// Where the next frame starts in some data.
pub(crate) fn find_start(data: &[u8]) -> Option<usize> {
    let last = data.len().checked_sub(HEADER)?;
    // The first byte of the second block rules out most places.
    (0..=last).find(|&at| data[at + BLOCK] >> 5 == 1 && is_start(&data[at..]))
}

impl System {
    /// Finds out the kind of a frame. If it is damaged, that is the one before.
    pub fn find(frame: &[u8], before: Option<System>) -> Option<System> {
        if !is_start(frame) {
            return before;
        }
        // The source of the video, which has its own identifier. The header tells
        // only 50 or 60 Hz.
        let source = frame.get(448..453).filter(|pack| pack[0] == 0x60);
        let (kind, is_50) = match source {
            Some(pack) if pack[3] != 0xff => (Some(pack[3] & 0x1f), pack[3] & 0x20 != 0),
            _ => (None, frame[3] & 0x80 != 0),
        };
        let system = |channels, kind| System {
            is_50,
            channels,
            kind,
        };
        Some(match kind {
            Some(0 | 1) => system(1, Kind::Standard),
            Some(4) => system(2, Kind::Standard),
            Some(0x14) => system(4, Kind::Interlaced),
            Some(0x18) => system(2, Kind::Progressive),
            _ => before.unwrap_or(system(1, Kind::Standard)),
        })
    }

    /// The number of sequences in a channel.
    pub fn sequences(&self) -> usize {
        if self.is_50 { 12 } else { 10 }
    }

    /// The size of a frame.
    pub fn size(&self) -> usize {
        self.channels * self.sequences() * SEQUENCE
    }

    /// How many frames there are in how many seconds.
    pub fn rate(&self) -> (u32, u32) {
        let factor = match self.kind {
            Kind::Progressive => 2,
            _ => 1,
        };
        match self.is_50 {
            true => (25 * factor, 1),
            false => (30_000 * factor, 1001),
        }
    }

    /// When a frame starts, in nanoseconds.
    pub fn time(&self, frame: u64) -> i64 {
        let (frames, seconds) = self.rate();
        let time = u128::from(frame) * u128::from(seconds) * 1_000_000_000;
        let time = (time + u128::from(frames) / 2) / u128::from(frames);
        i64::try_from(time).unwrap_or(i64::MAX)
    }

    pub fn info(&self, frame: &[u8]) -> VideoInfo {
        let (width, height, aspect, wide) = match (self.kind, self.is_50) {
            (Kind::Standard, false) => (720, 480, (8, 9), (32, 27)),
            (Kind::Standard, true) => (720, 576, (16, 15), (64, 45)),
            (Kind::Interlaced, false) => (1280, 1080, (3, 2), (3, 2)),
            (Kind::Interlaced, true) => (1440, 1080, (4, 3), (4, 3)),
            (Kind::Progressive, _) => (960, 720, (4, 3), (4, 3)),
        };
        let is_wide = is_wide(frame);
        VideoInfo {
            width,
            height,
            pixel_aspect: Some(if is_wide { wide } else { aspect }),
        }
    }
}

/// Whether the picture has an aspect ratio of 16:9.
fn is_wide(frame: &[u8]) -> bool {
    // The control of the video is in another block in every second sequence.
    let mut packs = frame.chunks(SEQUENCE).zip([453, 248].into_iter().cycle());
    let pack = packs.find_map(|(sequence, at)| sequence.get(at..at + 5).filter(|p| p[0] == 0x61));
    // For home use, and not DVCPRO.
    let is_consumer = frame.get(4).is_some_and(|byte| byte & 7 == 0);
    pack.is_some_and(|pack| match pack[2] & 7 {
        2 => true,
        7 => is_consumer,
        _ => false,
    })
}
