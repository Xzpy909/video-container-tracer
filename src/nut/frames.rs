//! Goes from frame to frame.

use std::io::{Read, Seek};

use super::header::{Block, Fields, Kind, Main, Stream, block, find};
use crate::Result;
use crate::ogg::checksum;
use crate::source::Source;

/// Enough for what comes before the contents of a frame.
const HEAD: usize = 128;

mod flag {
    pub const KEY: u64 = 1;
    pub const TIME: u64 = 8;
    pub const STREAM: u64 = 16;
    pub const SIZE: u64 = 32;
    pub const CHECKSUM: u64 = 64;
    pub const RESERVED: u64 = 128;
    pub const SIDE_DATA: u64 = 256;
    pub const ELIDED: u64 = 1024;
    pub const MATCH_TIME: u64 = 2048;
    pub const CODED: u64 = 4096;
}

/// The times of a stream.
#[derive(Debug, Clone, Copy)]
struct Clock {
    /// How long a unit is, or `None` if the header is missing.
    unit: Option<(u32, u32)>,
    bits: u32,
    max_step: u64,
    /// The time of the frame before.
    last: i64,
}

/// A frame whose contents were not read yet.
#[derive(Debug, Clone, Copy)]
pub(super) struct Frame {
    pub stream: usize,
    pub offset: u64,
    /// In nanoseconds, as the file counts.
    pub time: i64,
    pub is_key: bool,
    pub has_side_data: bool,
    /// Which bytes are left out at its start.
    pub elided: usize,
    pub data: u64,
    pub size: u64,
    /// Whether the file ends in it.
    pub is_cut: bool,
    /// The place where reading can start for it.
    pub place: u64,
}

/// Where reading can start.
#[derive(Debug, Clone)]
pub(super) struct Place {
    pub offset: u64,
    /// In nanoseconds. No frame after it is earlier.
    pub time: i64,
    /// The last time of each stream, if the file does not have that.
    last: Option<Vec<i64>>,
}

pub(super) struct Frames<R> {
    pub source: Source<R>,
    pub main: Main,
    clocks: Vec<Clock>,
    /// Where the first frame is.
    pub first: u64,
    position: u64,
    /// The last place where reading could start.
    place: u64,
    /// Where it went on after the last damage.
    resumed: u64,
    /// Places in files that have none themselves.
    places: Vec<Place>,
}

/// So many units, in nanoseconds.
fn nanoseconds(units: i64, (numerator, denominator): (u32, u32)) -> i64 {
    let divisor = i128::from(denominator);
    let time = i128::from(units) * i128::from(numerator) * 1_000_000_000;
    let time = (time + divisor / 2).div_euclid(divisor);
    time.clamp(i64::MIN.into(), i64::MAX.into()) as i64
}

impl<R: Read + Seek> Frames<R> {
    pub fn new(source: Source<R>, main: Main, streams: &[Option<Stream>], first: u64) -> Frames<R> {
        let clocks = streams.iter().map(|stream| Clock {
            unit: stream
                .as_ref()
                .map(|stream| main.time_bases[stream.time_base]),
            bits: stream.as_ref().map_or(0, |stream| stream.time_bits),
            max_step: stream.as_ref().map_or(u64::MAX, |stream| stream.max_step),
            last: 0,
        });
        Frames {
            clocks: clocks.collect(),
            source,
            main,
            first,
            position: first,
            place: first,
            resumed: 0,
            places: Vec::new(),
        }
    }

    /// Whether the header of a stream was found. Its frames are left out otherwise.
    pub fn is_known(&self, stream: usize) -> bool {
        self.clocks[stream].unit.is_some()
    }

    pub fn position(&self) -> u64 {
        self.position
    }

    /// Goes to a place where reading can start.
    pub fn go_to(&mut self, place: &Place) {
        self.position = place.offset;
        self.place = place.offset;
        self.resumed = 0;
        if let Some(last) = &place.last {
            for (clock, &last) in self.clocks.iter_mut().zip(last) {
                clock.last = last;
            }
        }
    }

    /// The first frame.
    pub fn start(&self) -> Place {
        Place {
            offset: self.first,
            time: i64::MIN,
            last: Some(vec![0; self.clocks.len()]),
        }
    }

    /// Finds the next place where reading can start, from a position on.
    pub fn place_from(&mut self, position: u64) -> Result<Option<Place>> {
        if self.main.is_pipe {
            let index = self.places.partition_point(|place| place.offset < position);
            return Ok(self.places.get(index).cloned());
        }
        let mut from = position.max(self.first);
        let end = self.source.length();
        while let Some((offset, _, block)) =
            find(&mut self.source, from, end, |kind| kind == Kind::Sync)?
        {
            if let Some((time, unit)) = self.sync_time(&block) {
                return Ok(Some(Place {
                    offset,
                    time: nanoseconds(time, unit),
                    last: None,
                }));
            }
            from = offset + 1;
        }
        Ok(None)
    }

    /// The last place at or before a position.
    pub fn place_of(&self, frame: &Frame) -> Place {
        if self.main.is_pipe {
            let index = self
                .places
                .partition_point(|place| place.offset <= frame.offset);
            return match index.checked_sub(1) {
                Some(index) => self.places[index].clone(),
                None => self.start(),
            };
        }
        Place {
            offset: frame.place,
            time: 0,
            last: None,
        }
    }

    /// Goes through all frames to find places where reading can start. Returns when
    /// the last ones of each stream are.
    pub fn add_places(&mut self, mut found: impl FnMut(&Frame)) -> Result<()> {
        const DISTANCE: u64 = 64 << 10;
        self.go_to(&self.start());
        loop {
            let last: Vec<i64> = self.clocks.iter().map(|clock| clock.last).collect();
            let Some(frame) = self.next()? else {
                break;
            };
            // After damage, reading goes back a little. What was found there is wrong.
            let good = self
                .places
                .partition_point(|place| place.offset <= frame.offset);
            self.places.truncate(good);
            let before = self.places.last();
            if before.is_none_or(|place| frame.offset - place.offset >= DISTANCE) {
                self.places.push(Place {
                    offset: frame.offset,
                    time: frame.time,
                    last: Some(last),
                });
            } else if let Some(place) = self.places.last_mut() {
                place.time = place.time.min(frame.time);
            }
            found(&frame);
        }
        let mut earliest = i64::MAX;
        for place in self.places.iter_mut().rev() {
            earliest = earliest.min(place.time);
            place.time = earliest;
        }
        Ok(())
    }

    /// The time in a syncpoint, and its unit.
    fn sync_time(&self, block: &Block) -> Option<(i64, (u32, u32))> {
        let time = Fields::new(&block.contents).number()?;
        let count = self.main.time_bases.len() as u64;
        let unit = self.main.time_bases[(time % count) as usize];
        Some((i64::try_from(time / count).ok()?, unit))
    }

    /// Takes the time of a syncpoint for all streams.
    fn sync(&mut self, block: &Block) -> Option<()> {
        let (time, unit) = self.sync_time(block)?;
        for clock in &mut self.clocks {
            let own = clock.unit.unwrap_or((1, 1));
            let time = i128::from(time) * i128::from(unit.0) * i128::from(own.1);
            let time = time.div_euclid(i128::from(unit.1) * i128::from(own.0));
            clock.last = time.clamp(0, i64::MAX.into()) as i64;
        }
        Some(())
    }

    fn head(&mut self, at: u64) -> Result<Vec<u8>> {
        let mut head = vec![0; HEAD];
        let count = self.source.read_at(at, &mut head)?;
        head.truncate(count);
        Ok(head)
    }

    /// Reads what is before the contents of a frame. Also returns its time in the units
    /// of the stream. This is `None` if it is damaged.
    fn parse(&self, head: &[u8], at: u64) -> Option<(Frame, i64)> {
        let main = &self.main;
        // FFmpeg counts from after the first byte.
        if !main.is_pipe && at >= self.place + main.max_distance {
            return None;
        }
        let mut fields = Fields::new(head);
        let code = main.codes[usize::from(*fields.bytes(1)?.first()?)].as_ref()?;
        let mut flags = code.flags;
        if flags & flag::CODED != 0 {
            flags ^= fields.number()?;
        }
        let mut stream = code.stream;
        if flags & flag::STREAM != 0 {
            stream = fields.number_below(main.streams as u64)? as usize;
        }
        let clock = &self.clocks[stream];
        let mut time = clock.last.checked_add(code.step)?;
        if flags & flag::TIME != 0 {
            let coded = i64::try_from(fields.number()?).ok()?;
            let range = 1i64 << clock.bits;
            time = match coded < range {
                // The lower bits of a time close to the last one.
                true => {
                    let start = clock.last.checked_sub((range - 1) / 2)?;
                    start.checked_add(coded.wrapping_sub(start) & (range - 1))?
                }
                false => coded - range,
            };
        }
        let mut size = code.size;
        if flags & flag::SIZE != 0 {
            let more = fields.number()?.checked_mul(code.multiplier)?;
            size = size.checked_add(more)?;
        }
        if flags & flag::MATCH_TIME != 0 {
            fields.number()?;
        }
        let mut elided = code.elided;
        if flags & flag::ELIDED != 0 {
            elided = fields.number_below(main.elided.len() as u64)? as usize;
        }
        let mut reserved = code.reserved;
        if flags & flag::RESERVED != 0 {
            reserved = fields.number()?;
        }
        for _ in 0..reserved {
            fields.number()?;
        }
        if size > 4096 {
            elided = 0;
        }
        size = size.checked_sub(main.elided[elided].len() as u64)?;
        if flags & flag::CHECKSUM != 0 {
            fields.bytes(4)?;
            if checksum(&head[..fields.at]) != 0 {
                return None;
            }
        } else if !main.is_pipe && size > 2 * main.max_distance
            || clock.last.abs_diff(time) > clock.max_step
        {
            return None;
        }
        let data = at + fields.at as u64;
        let left = self.source.length() - data;
        let frame = Frame {
            stream,
            offset: at,
            time: nanoseconds(time, clock.unit.unwrap_or((1, 1))),
            is_key: flags & flag::KEY != 0,
            has_side_data: flags & flag::SIDE_DATA != 0,
            elided,
            data,
            size: size.min(left),
            is_cut: size > left,
            place: self.place,
        };
        Some((frame, time))
    }

    pub fn next(&mut self) -> Result<Option<Frame>> {
        loop {
            let at = self.position;
            let head = self.head(at)?;
            if head.is_empty() {
                return Ok(None);
            }
            if let Some(kind) = Kind::of(&head) {
                if let Some(block) = block(&mut self.source, at)? {
                    let is_valid = kind != Kind::Sync || self.sync(&block).is_some();
                    if is_valid {
                        if kind == Kind::Sync {
                            self.place = at;
                        }
                        self.position = block.end;
                        continue;
                    }
                }
            } else if let Some((frame, time)) = self.parse(&head, at) {
                self.clocks[frame.stream].last = time;
                self.position = frame.data + frame.size;
                if self.is_known(frame.stream) {
                    return Ok(Some(frame));
                }
                continue;
            }
            // The size of a frame before may be wrong, so this looks at everything from
            // the last good place on.
            let from = self.place.max(self.resumed) + 1;
            let end = self.source.length();
            let is_pipe = self.main.is_pipe;
            let found = find(&mut self.source, from, end, |kind| {
                kind == Kind::Sync || is_pipe
            })?;
            self.position = found.map_or(end, |(offset, ..)| offset);
            self.resumed = self.position;
        }
    }

    /// If what follows the last frame shows that something is wrong with it, this
    /// returns how much of it is good.
    pub fn damage(&mut self, frame: &Frame) -> Result<Option<u64>> {
        let end = frame.data + frame.size;
        if frame.is_cut {
            return Ok(Some(frame.size));
        }
        let head = self.head(end)?;
        let is_good = Kind::of(&head).is_some() || self.parse(&head, end).is_some();
        // At the end of the file, it can be cut off.
        if is_good || head.len() < HEAD {
            return Ok(None);
        }
        let next = find(&mut self.source, frame.data, end, |kind| kind == Kind::Sync)?;
        Ok(Some(
            next.map_or(frame.size, |(offset, ..)| offset - frame.data),
        ))
    }
}
