//! Parts of a file with a clock of their own.
//!
//! DVDs, and even more so the files of DVD recorders, are joined from recordings
//! that each start with their own time. This finds out where, so that the times
//! go on over all of them.

use super::{Demuxer, Found, PROBE, Packets, Start};
use crate::pes::nanoseconds;
use crate::{Result, TrackKind};

/// Up to this size, the whole file is searched. In larger ones, this looks at
/// places in between.
const SMALL: u64 = 16 << 20;

/// How many places to look at first in a larger file, and at most.
const PLACES: u64 = 64;
const MAX_PLACES: usize = 1024;

/// Reading everything is faster over short distances.
const SHORT: u64 = 256 << 10;

/// The clock may be this much later in the next pack, in units of 1/90000
/// seconds. The specification says 0.7 seconds.
const MAX_STEP: u64 = 10 * 90_000;

/// Fewer bytes in a second are unlikely.
const MIN_RATE: u64 = 25_000;

/// What to look at first when looking for the end, and at most.
const FIRST_STEP: u64 = 1 << 20;
const MAX_STEPS: u64 = 8 << 20;

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Segment {
    /// Where it starts in the program stream.
    pub position: u64,
    /// The time in the file that counts as 0, in units of 1/90000 seconds.
    pub start: Option<u64>,
    /// When it starts, from the start of the file, in nanoseconds.
    pub offset: i64,
    /// How long it is until the next one starts.
    length: i64,
    /// How long it is with all tracks.
    full_length: Option<i64>,
}

/// How much earlier the time of something can be than that of what comes before it, if
/// there is no other clock.
const MAX_DISORDER: u64 = 5 * 90_000;

/// Whether the clock starts again between two packs that follow each other.
pub(super) fn is_jump<P: Packets>(last: u64, clock: u64) -> bool {
    if P::HAS_ROUGH_CLOCK {
        // At the end of its range it goes on from 0, for sound and video in turn.
        const RANGE: u64 = 1 << 33;
        let ahead = clock.wrapping_sub(last) % RANGE;
        return ahead > MAX_STEP && ahead < RANGE - MAX_DISORDER;
    }
    clock < last || clock > last + MAX_STEP
}

/// When pictures or sound start and end, from some time on, in nanoseconds.
#[derive(Default)]
struct Extent {
    /// The start of each picture or frame of sound, and how long it lasts.
    times: Vec<(i64, i64)>,
}

impl Extent {
    fn start(&self) -> Option<i64> {
        // After damage they can be from another time.
        const NEAR: i64 = 10_000_000_000;
        let first = self.times.first()?.0;
        let near = self.times.iter().map(|time| time.0);
        near.filter(|time| *time > first.saturating_sub(NEAR)).min()
    }

    fn end(&mut self) -> Option<i64> {
        self.times.sort_unstable();
        // Not all pictures tell how long they last. Then it is as long as others.
        let steps = self.times.windows(2).rev().take(8);
        let step = steps
            .map(|two| two[1].0 - two[0].0)
            .filter(|&step| step > 0);
        let step = step.min().unwrap_or(0);
        let end = |&(time, duration): &(i64, i64)| {
            time.saturating_add(if duration > 0 { duration } else { step })
        };
        self.times.iter().map(end).max()
    }
}

impl<P: Packets> Demuxer<P> {
    pub(super) fn segment_at(&self, position: u64) -> usize {
        let after = self
            .segments
            .partition_point(|segment| segment.position <= position);
        after.saturating_sub(1)
    }

    /// Where a segment ends in the program stream.
    pub(super) fn end_of(&self, segment: usize) -> u64 {
        let next = self.segments.get(segment + 1);
        next.map_or(self.packs.length(), |next| next.position)
    }

    /// Whether the pack after one with a new clock has a clock that fits.
    pub(super) fn is_confirmed(&mut self, clock: u64, end: u64) -> Result<bool> {
        let next = self.packs.next_clock(end)?;
        Ok(next.is_none_or(|next| !is_jump::<P>(clock, next)))
    }

    /// Finds the places where the clock starts again.
    pub(super) fn find_segments(&mut self) -> Result<()> {
        let length = self.packs.length();
        let mut found = Vec::new();
        if length <= SMALL {
            self.find_jumps(0, length, &mut found)?;
        } else {
            let mut places = Vec::new();
            for number in 0..PLACES {
                places.extend(self.packs.find_pack(length / PLACES * number)?);
            }
            // The last pack.
            places.extend(self.packs.find_pack(length - SHORT)?);
            let mut count = places.len();
            let mut pairs: Vec<_> = places.windows(2).map(|two| (two[0], two[1])).collect();
            while let Some((from, to)) = pairs.pop() {
                let distance = to.0.saturating_sub(from.0);
                let is_likely = to.1.clock >= from.1.clock && {
                    let time = to.1.clock - from.1.clock;
                    let slowest = MAX_STEP + distance * 90_000 / MIN_RATE;
                    let bytes = from.1.rate.max(to.1.rate) * 3 / 2 * (time + 90_000) / 90_000;
                    time <= slowest && distance <= bytes
                };
                if is_likely || distance == 0 {
                    continue;
                }
                if distance <= SHORT {
                    self.find_jumps(from.0, to.0, &mut found)?;
                    continue;
                }
                count += 1;
                if count > MAX_PLACES {
                    break;
                }
                let middle = self.packs.find_pack(from.0 + distance / 2)?;
                match middle.filter(|middle| middle.0 < to.0) {
                    Some(middle) => pairs.extend([(from, middle), (middle, to)]),
                    None => self.find_jumps(from.0, to.0, &mut found)?,
                }
            }
        }
        found.sort_unstable();
        found.dedup();
        self.segments
            .extend(found.into_iter().map(|position| Segment {
                position,
                ..Segment::default()
            }));
        Ok(())
    }

    /// Looks at all packs from one position up to and including the one at
    /// another.
    fn find_jumps(&mut self, from: u64, to: u64, found: &mut Vec<u64>) -> Result<()> {
        let mut position = from;
        let mut last = None;
        while let Some(item) = self.packs.next(&mut position)? {
            if item.position > to {
                break;
            }
            let Some(pack) = item.pack else {
                continue;
            };
            if last.is_some_and(|last| is_jump::<P>(last, pack.clock)) {
                if !self.is_confirmed(pack.clock, item.end)? {
                    continue;
                }
                found.push(item.position);
            }
            last = Some(pack.clock);
        }
        Ok(())
    }

    /// Finds out when all segments start and end.
    pub(super) fn measure_all(&mut self) -> Result<()> {
        for segment in 0..self.segments.len() {
            self.measure_start(segment)?;
            self.measure_end(segment)?;
        }
        self.join_segments();
        Ok(())
    }

    /// Adds a segment that was only found while reading.
    pub(super) fn add_segment(&mut self, position: u64) -> Result<()> {
        let frames = std::mem::take(&mut self.frames);
        let states = self.states.clone();
        for state in &mut self.states {
            state.is_selected = true;
            state.start = Start::Now;
        }
        let selects_all = std::mem::replace(&mut self.selects_all, true);
        self.finds_segments = false;
        let segment = self.segment + 1;
        let new = Segment {
            position,
            ..Segment::default()
        };
        self.segments.insert(segment, new);
        let mut result = self.measure_end(segment - 1);
        result = result.and_then(|()| self.measure_start(segment));
        result = result.and_then(|()| self.measure_end(segment));
        self.join_segments();
        self.finds_segments = true;
        self.selects_all = selects_all;
        for (track, state) in self.states.iter_mut().enumerate() {
            *state = states.get(track).copied().unwrap_or(super::State {
                is_selected: selects_all,
                start: Start::Now,
            });
        }
        self.go_to(position);
        self.frames = frames;
        result
    }

    /// Lets each segment start when the one before it ends.
    fn join_segments(&mut self) {
        let mut offset = 0i64;
        for segment in &mut self.segments {
            segment.offset = offset;
            offset = offset.saturating_add(segment.length);
        }
        self.programs[0].start_time = self.segments[0].start;
        let ends = self.segments.iter().filter_map(|segment| {
            let length = segment.full_length?;
            Some(segment.offset.saturating_add(length))
        });
        // If the times are wrong, this makes no sense.
        const MIN_BYTES_PER_SECOND: i128 = 500;
        let length = i128::from(self.packs.length());
        self.duration = ends.max().filter(|&end| {
            let expected = i128::from(end) * MIN_BYTES_PER_SECOND / 1_000_000_000;
            end > 0 && length >= expected
        });
    }

    /// Takes the pictures and the sound that were read.
    fn collect(&mut self, segment: usize, base: &mut Option<u64>, extents: &mut [Extent; 2]) {
        while let Some(Found {
            track,
            segment: other,
            frame,
        }) = self.frames.pop_front()
        {
            let extent = match self.tracks[track].kind() {
                TrackKind::Video => &mut extents[0],
                TrackKind::Audio => &mut extents[1],
                _ => continue,
            };
            let Some(time) = frame.presentation.filter(|_| other == segment) else {
                continue;
            };
            let base = *base.get_or_insert(time);
            let shown = frame.display.map(|display| i64::from(display.duration));
            let duration = frame
                .duration
                .or(shown.map(|duration| duration * 1000 / 27));
            let time = nanoseconds(time, base).saturating_add(frame.delay);
            extent.times.push((time, duration.unwrap_or(0)));
        }
    }

    /// Finds the first time of a segment.
    fn measure_start(&mut self, segment: usize) -> Result<()> {
        // Pictures are not in the order in which they are shown, so the first
        // ones do not have the earliest time.
        const PICTURES: usize = 8;
        let from = self.segments[segment].position;
        self.go_to(from);
        let mut base = None;
        let mut extents = [Extent::default(), Extent::default()];
        let kinds = [TrackKind::Video, TrackKind::Audio];
        let is_there = kinds.map(|kind| self.tracks.iter().any(|track| track.kind() == kind));
        loop {
            let goes_on = self.read_item()?;
            self.collect(segment, &mut base, &mut extents);
            let [video, sound] = &extents;
            let is_enough = (video.times.len() >= PICTURES || !is_there[0])
                && (!sound.times.is_empty() || !is_there[1]);
            let is_far = self.position.saturating_sub(from) > PROBE;
            if !goes_on || is_enough || is_far || self.segment != segment {
                break;
            }
        }
        let [video, sound] = extents.map(|extent| extent.start());
        let start = match segment {
            // Here the sound may start before the video.
            0 => video.into_iter().chain(sound).min(),
            _ => video.or(sound),
        };
        // Back to units of 1/90000 seconds.
        self.segments[segment].start = base.zip(start).map(|(base, start)| {
            let ticks = (i128::from(start) * 9 + 50_000).div_euclid(100_000);
            (i128::from(base) + ticks).rem_euclid(1 << 33) as u64
        });
        Ok(())
    }

    /// Finds out how long a segment is.
    fn measure_end(&mut self, segment: usize) -> Result<()> {
        let from = self.segments[segment].position;
        let to = self.end_of(segment);
        let mut base = self.segments[segment].start;
        if base.is_none() {
            return Ok(());
        }
        let mut size = FIRST_STEP;
        loop {
            let start = to.saturating_sub(size).max(from);
            self.go_to(start);
            let mut extents = [Extent::default(), Extent::default()];
            loop {
                let goes_on = self.read_item()?;
                self.collect(segment, &mut base, &mut extents);
                if !goes_on || self.segment != segment {
                    break;
                }
            }
            let has_video = self.tracks.iter().any(|track| track.video.is_some());
            let has_enough = !extents[0].times.is_empty() || !has_video;
            let [video, sound] = extents.each_mut().map(Extent::end);
            let end = video.into_iter().chain(sound).max();
            if (has_enough && end.is_some()) || start == from || size >= MAX_STEPS {
                let segment = &mut self.segments[segment];
                segment.length = video.or(sound).unwrap_or(0).max(0);
                segment.full_length = end;
                return Ok(());
            }
            size *= 2;
        }
    }
}
