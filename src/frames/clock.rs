//! The times of pictures of MPEG-1 and MPEG-2 for which the file has none. On
//! DVDs, that is most of them.

use super::{Display, Frame};

/// Units of 1/27000000 seconds in one of 1/90000 seconds.
const PARTS: u64 = 300;

/// Counts on from the pictures that have a time.
///
/// A picture that others refer to is shown when the next one of these is decoded,
/// after all that come between them. So it is kept until then.
#[derive(Default)]
pub(crate) struct PictureClock {
    reference: Option<Frame>,
    /// The pictures after `reference`, which are shown before it.
    others: Vec<Frame>,
    /// When the next picture is shown, in units of 1/27000000 seconds.
    next: Option<u64>,
    /// How long the last picture is shown.
    duration: u32,
    /// Whether there was a picture since the start.
    has_started: bool,
    /// Whether the first pictures were shown before one that is not there.
    is_missing: bool,
}

/// Damaged streams must not fill the memory.
const MAX_OTHERS: usize = 64;

/// When a picture is shown, in units of 1/27000000 seconds.
pub(crate) fn precise_time(frame: &Frame) -> Option<u64> {
    let delay = (frame.delay.max(0) as u64 * 27 + 500) / 1000;
    Some(frame.presentation? * PARTS + delay)
}

/// Sets when a picture is shown.
pub(crate) fn set_time(frame: &mut Frame, time: u64) {
    frame.presentation = Some(time / PARTS);
    frame.delay = ((time % PARTS * 1000 + 13) / 27) as i64;
}

impl PictureClock {
    /// Sets the time of the first picture that is shown.
    pub fn starting_at(time: u64) -> PictureClock {
        PictureClock {
            next: Some(time),
            ..PictureClock::default()
        }
    }

    /// A clock for another place in the same video.
    pub fn restarted(&self) -> PictureClock {
        PictureClock {
            duration: self.duration,
            ..PictureClock::default()
        }
    }

    pub fn push(&mut self, frame: Frame, out: &mut Vec<Frame>) {
        if frame.display.is_none_or(|display| display.is_reference) {
            self.flush(out);
            self.reference = Some(frame);
        } else {
            self.is_missing |= !self.has_started;
            self.others.push(frame);
            if self.reference.is_none() || self.others.len() > MAX_OTHERS {
                self.flush(out);
            }
        }
        self.has_started = true;
    }

    /// Takes the last pictures. What comes next does not belong to them.
    pub fn end(&mut self, out: &mut Vec<Frame>) {
        self.flush(out);
        *self = self.restarted();
    }

    fn flush(&mut self, out: &mut Vec<Frame>) {
        let reference = self.reference.take();
        if reference.is_some() && std::mem::take(&mut self.is_missing) {
            self.next = self.next.map(|next| next + u64::from(self.duration));
        }
        let has_reference = reference.is_some();
        // In the order in which they are shown.
        let mut frames = std::mem::take(&mut self.others);
        frames.extend(reference);
        let before = self.duration;
        let mut durations = Vec::with_capacity(frames.len());
        for frame in &frames {
            let own = frame.display.map_or(0, |display: Display| display.duration);
            self.duration = if own > 0 { own } else { self.duration };
            durations.push(u64::from(self.duration));
        }
        let mut times: Vec<Option<u64>> = frames.iter().map(precise_time).collect();
        for (time, duration) in times.iter_mut().zip(&durations) {
            *time = time.or(self.next);
            self.next = time.filter(|_| *duration > 0).map(|time| time + duration);
        }
        // Those before the first one with a time.
        for index in (1..times.len()).rev() {
            let duration = Some(durations[index - 1]).filter(|&duration| duration > 0);
            let time = times[index].zip(duration);
            let time = time.and_then(|(time, duration)| time.checked_sub(duration));
            times[index - 1] = times[index - 1].or(time);
        }
        let first = times.first().copied().flatten();
        for (frame, time) in frames.iter_mut().zip(&times) {
            let (None, Some(time)) = (frame.presentation, *time) else {
                continue;
            };
            set_time(frame, time);
            if frame.display.is_none_or(|display| display.is_reference) {
                // It is decoded when the one before it is shown.
                let before = if before > 0 { before } else { self.duration };
                let decoding = first.and_then(|first| first.checked_sub(before.into()));
                frame.decoding = frame.decoding.or(decoding.map(|time| time / PARTS));
            }
        }
        if has_reference {
            out.extend(frames.pop());
        }
        out.append(&mut frames);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: u32 = 1_080_000;

    /// Pictures with their kind, time in frames, and how many fields they last.
    fn times(pictures: &[(char, Option<u64>, u32)]) -> Vec<Option<u64>> {
        let mut clock = PictureClock::default();
        let mut out = Vec::new();
        for &(kind, time, fields) in pictures {
            let frame = Frame {
                presentation: time.map(|time| time * 3600),
                display: Some(Display {
                    is_reference: kind != 'B',
                    duration: FRAME / 2 * fields,
                }),
                data: vec![kind as u8],
                ..Frame::default()
            };
            clock.push(frame, &mut out);
        }
        clock.end(&mut out);
        let kinds: Vec<u8> = out.iter().map(|frame| frame.data[0]).collect();
        let expected: Vec<u8> = pictures.iter().map(|picture| picture.0 as u8).collect();
        assert_eq!(kinds, expected);
        let fields = |frame| precise_time(frame).map(|time| time / u64::from(FRAME / 2));
        out.iter().map(fields).collect()
    }

    #[test]
    fn counting_on() {
        let pictures = [
            ('I', Some(10), 2),
            ('B', None, 2),
            ('B', None, 2),
            ('P', None, 2),
            ('B', None, 2),
            ('P', None, 2),
            ('P', Some(100), 2),
            ('P', None, 2),
        ];
        let expected = [20, 16, 18, 24, 22, 26, 200, 202].map(Some);
        assert_eq!(times(&pictures), expected);
    }

    #[test]
    fn movie_on_television() {
        // 3, 2, 3, 2 fields in the order in which they are shown.
        let pictures = [
            ('I', Some(10), 3),
            ('P', None, 2),
            ('B', None, 2),
            ('B', None, 3),
            ('P', None, 3),
        ];
        assert_eq!(times(&pictures), [20, 28, 23, 25, 30].map(Some));
    }

    #[test]
    fn starting_in_the_middle() {
        let pictures = [('B', Some(10), 2), ('P', None, 2), ('B', None, 2)];
        // A picture that is not there comes after the first one.
        assert_eq!(times(&pictures), [20, 26, 24].map(Some));
        assert_eq!(times(&[('I', None, 2), ('B', None, 2)]), [None, None]);
    }
}
