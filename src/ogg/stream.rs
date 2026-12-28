//! Divides the pages of a stream into packets, and finds out their times.
//!
//! A page only tells the position of the last packet that ends in it. The others
//! follow from how long each packet lasts.

use super::codecs::{Contents, Layout, Position, Rate, duration};
use super::pages::Page;
use crate::avi::Clock;
use crate::avi::video::Video;
use crate::frames::{Framer, Mark};
use crate::{Codec, Packet, TrackKind};

/// What is known about a stream from its headers and its first packets.
pub(super) struct Stream {
    pub serial: u32,
    /// Where its first page is.
    pub offset: u64,
    /// The Skeleton has none.
    pub track: Option<usize>,
    pub kind: TrackKind,
    pub codec: Codec,
    pub layout: Layout,
    pub rate: Rate,
    pub skipped: i64,
    /// How many packets with headers there are.
    pub headers: usize,
    /// Where the first packet is that is no header, in units, and in nanoseconds.
    pub first: Option<(i64, i64)>,
    /// How much later the positions of packets are than their start, in units. Some
    /// programs that made OGM wrote their end.
    pub shift: i64,
    /// Where the first packet of a video is that starts before 0. Only positive numbers
    /// can be put in order.
    origin: i64,
    /// Finds the times of pictures if they are not in the order in which they are
    /// shown. What it learned from headers stays after going to another place.
    video: Option<(Video, Clock)>,
}

impl Stream {
    pub fn new(
        (serial, offset): (u32, u64),
        track: Option<usize>,
        headers: usize,
        contents: &Contents,
    ) -> Stream {
        Stream {
            serial,
            offset,
            track,
            kind: contents.track.kind(),
            codec: contents.track.codec,
            layout: contents.layout.clone(),
            rate: contents.rate,
            skipped: contents.skipped,
            headers,
            first: None,
            shift: 0,
            origin: 0,
            video: contents.layout.video(&contents.track, contents.rate),
        }
    }

    /// Whether it counts for how long the file lasts.
    pub fn is_timed(&self) -> bool {
        self.layout != Layout::Unknown && matches!(self.kind, TrackKind::Video | TrackKind::Audio)
    }

    fn time(&self, units: i64) -> i64 {
        self.rate.time(units.saturating_sub(self.skipped))
    }

    /// About when a page is in the file, in nanoseconds.
    pub fn page_time(&self, page: &Page) -> Option<i64> {
        let units = self.layout.place(page.granule?)?;
        Some(self.time(units.saturating_sub(self.shift)))
    }
}

/// A place in the file: that of a page, and the number of the packet in it.
pub(super) fn place(offset: u64, number: usize) -> u64 {
    offset << 8 | number as u64
}

/// The offset of a page from a place.
pub(super) fn offset(place: u64) -> u64 {
    place >> 8
}

/// Makes packets later, or earlier.
fn move_times(packets: &mut [Packet], by: i64) {
    for packet in packets {
        packet.time = packet.time.map(|time| time.saturating_add(by));
        packet.decode_time = packet.decode_time.map(|time| time.saturating_add(by));
    }
}

/// A packet without its time.
struct Unit {
    data: Vec<u8>,
    place: u64,
    is_damaged: bool,
}

/// Where reading is in a stream. Its packets have the [`place`] instead of the offset,
/// and times as in the file.
pub(super) struct State {
    /// How many packets with headers still come.
    headers: usize,
    /// A packet that goes on in the next page.
    partial: Option<Unit>,
    /// The number of the next page.
    sequence: Option<u32>,
    /// Where the next packet starts, in units.
    next: Option<i64>,
    /// Whether nothing was read since the start of the stream.
    is_start: bool,
    /// Whether pages were left out before the next one.
    is_idle: bool,
    /// Whether the position of the last page was before what was expected.
    is_lower: bool,
    /// How far the position of the last page was from what was expected, if it did not
    /// count.
    deviation: i64,
    /// The size of the last block of Vorbis.
    block: Option<u32>,
    /// Divides sound that tells where its frames start.
    framer: Option<Framer>,
}

impl State {
    /// For reading from the start of the stream, or from somewhere else.
    pub fn new(stream: &mut Stream, track: Option<&crate::Track>, is_start: bool) -> State {
        if let Some((video, _)) = &mut stream.video {
            video.reset();
        }
        let framer = match stream.codec {
            _ if !matches!(stream.layout, Layout::Ogm(_)) => None,
            Codec::Mp3 | Codec::Ac3 | Codec::Dts => Some(Framer::new(stream.codec)),
            Codec::Aac if track.is_some_and(|track| track.config().is_none()) => {
                Some(Framer::new(Codec::Aac))
            }
            _ => None,
        };
        State {
            headers: if is_start { stream.headers } else { 0 },
            partial: None,
            sequence: None,
            next: None,
            is_start,
            is_idle: false,
            is_lower: false,
            deviation: 0,
            block: None,
            framer,
        }
    }

    /// Whether only headers were read so far.
    pub fn is_start(&self) -> bool {
        self.is_start
    }

    /// Leaves out a page. Packets after it are read as from the middle.
    pub fn skip(&mut self, stream: &mut Stream, track: &crate::Track) {
        if !self.is_idle {
            *self = State::new(stream, Some(track), false);
            self.is_idle = true;
        }
    }

    /// When the last packet that was read ends, also if there was nothing in it.
    pub fn end_time(&self, stream: &Stream) -> Option<i64> {
        Some(stream.time(self.next?))
    }

    /// Takes the next page. What is complete is added to `packets`.
    pub fn push(
        &mut self,
        stream: &mut Stream,
        page: &Page,
        data: &[u8],
        packets: &mut Vec<Packet>,
    ) {
        self.is_idle = false;
        let is_next = self
            .sequence
            .is_none_or(|sequence| sequence == page.sequence);
        self.sequence = Some(page.sequence.wrapping_add(1));
        let mut units = Vec::new();
        if !is_next {
            // The rest of the packet is missing.
            self.lose(&mut units);
            self.divide(stream, units, None, false, packets);
            self.gap(stream, packets);
            units = Vec::new();
        } else if !page.is_continued {
            self.lose(&mut units);
        }
        // Whether what comes next belongs to a packet whose start is missing.
        let mut is_rest = page.is_continued && self.partial.is_none();
        let mut unit = self.partial.take();
        let mut number = 0;
        let mut at = 0;
        let mut is_cut = false;
        for &size in &page.segments {
            let end = at + usize::from(size);
            let part = data
                .get(at.min(data.len())..end.min(data.len()))
                .unwrap_or(&[]);
            is_cut |= end > data.len();
            at = end;
            if is_cut && part.is_empty() && size > 0 {
                break;
            }
            if !is_rest {
                let unit = unit.get_or_insert_with(|| Unit {
                    data: Vec::new(),
                    place: place(page.offset, number),
                    is_damaged: false,
                });
                unit.data.extend(part);
                // Where the damage is in a page is not known.
                unit.is_damaged |= page.is_damaged;
            }
            if size < 255 {
                units.extend(unit.take());
                is_rest = false;
                number += 1;
            }
        }
        self.partial = unit;
        if is_cut {
            self.lose(&mut units);
        }
        // The position of damaged pages can be wrong too.
        let granule = page.granule.filter(|_| !page.is_damaged);
        self.divide(stream, units, granule, page.is_last, packets);
    }

    /// Nothing comes after this.
    pub fn end(&mut self, stream: &mut Stream, packets: &mut Vec<Packet>) {
        let mut units = Vec::new();
        self.lose(&mut units);
        self.divide(stream, units, None, false, packets);
        self.gap(stream, packets);
    }

    /// Takes a packet without its end.
    fn lose(&mut self, units: &mut Vec<Unit>) {
        let partial = self.partial.take().filter(|unit| !unit.data.is_empty());
        units.extend(partial.map(|unit| Unit {
            is_damaged: true,
            ..unit
        }));
    }

    /// Something is missing before what comes next.
    fn gap(&mut self, stream: &mut Stream, packets: &mut Vec<Packet>) {
        self.next = None;
        self.block = None;
        if let Some((video, clock)) = &mut stream.video {
            let count = packets.len();
            video.finish(clock, packets);
            move_times(&mut packets[count..], stream.rate.time(stream.origin));
        }
        if let Some(framer) = &mut self.framer {
            framer.end();
        }
        self.take_frames(packets);
    }

    /// Finds the times of the packets that end in a page.
    fn divide(
        &mut self,
        stream: &mut Stream,
        mut units: Vec<Unit>,
        granule: Option<i64>,
        is_last: bool,
        packets: &mut Vec<Packet>,
    ) {
        while self.headers > 0 && !units.is_empty() {
            units.remove(0);
            self.headers -= 1;
        }
        units.retain(|unit| !stream.layout.is_header(&unit.data));
        if units.is_empty() {
            return;
        }
        let is_start = std::mem::replace(&mut self.is_start, false);
        let is_sound = stream.kind == TrackKind::Audio;
        let is_vorbis = matches!(stream.layout, Layout::Vorbis(_));
        let mut all = Vec::with_capacity(units.len());
        for (number, unit) in units.iter().enumerate() {
            let mut details = stream.layout.details(&unit.data, self.block);
            self.block = details.block;
            if is_vorbis && is_start && number == 0 {
                // It only prepares the decoder for the next one.
                details.units = Some(0);
            }
            all.push(details);
        }
        let lengths = all.iter().map(|details| details.units.unwrap_or(0));
        let mut total = lengths.clone().fold(0i64, i64::saturating_add);
        let longest = lengths.max().unwrap_or(0);
        let last = all.last().and_then(|details| details.units).unwrap_or(0);
        let is_last_hidden = all.last().is_some_and(|details| details.is_hidden);
        let position = granule.map(|granule| stream.layout.position(granule, is_last_hidden));
        let expected = self.next.map(|next| next.saturating_add(total));
        // Where the first packet starts, and how much of the last ones is not for
        // listening.
        let mut trim = 0;
        let was_lower = std::mem::take(&mut self.is_lower);
        let before = std::mem::take(&mut self.deviation);
        let start = match position {
            Some(Position::End(end)) => {
                let is_trimmed = is_sound && is_last;
                match (self.next, expected) {
                    (Some(next), Some(expected)) if is_trimmed && end < expected => {
                        // Some programs write a position that makes no sense there.
                        trim = if end >= next { expected - end } else { 0 };
                        Some(next)
                    }
                    (None, _) if is_trimmed && is_start && end < total => {
                        trim = total - end;
                        Some(0)
                    }
                    // Some programs write positions that are wrong by a packet, but
                    // not twice in the same way.
                    (next, Some(expected))
                        if is_vorbis
                            && end != expected.saturating_add(before)
                            && end.abs_diff(expected) <= longest.unsigned_abs() =>
                    {
                        self.deviation = end - expected;
                        next
                    }
                    // Some programs leave out the position of a page. If the next one
                    // is also lower, everything goes on from there.
                    (Some(next), Some(expected)) if end < expected && !was_lower && before == 0 => {
                        self.is_lower = true;
                        Some(next)
                    }
                    // Nothing is missing, so the last picture is shown for longer. This is
                    // how FFmpeg leaves out pictures that are the same.
                    (Some(next), Some(expected)) if !is_sound && end > expected => {
                        let mut shown = all.iter_mut().rev();
                        if let Some(last) = shown.find(|details| details.units > Some(0)) {
                            let longer = end.saturating_sub(expected);
                            last.units = last.units.map(|units| units.saturating_add(longer));
                            total = total.saturating_add(longer);
                        }
                        Some(next)
                    }
                    _ => Some(end.saturating_sub(total)),
                }
            }
            Some(Position::Start(start)) => {
                let start = start.saturating_sub(total - last);
                if is_start && stream.is_timed() && start > 0 && start == last {
                    // The first packet cannot be that late.
                    stream.shift = start;
                }
                let start = start.saturating_sub(stream.shift);
                // Packets that last for several units are counted in more than one way,
                // and the last position is often wrong.
                let is_near =
                    |next: i64| is_last || is_sound && start.abs_diff(next) <= last.unsigned_abs();
                let next = self.next.filter(|_| stream.is_timed());
                next.filter(|&next| is_near(next)).or(Some(start))
            }
            Some(Position::Both(..) | Position::None) | None => self.next,
        };
        self.next = start.map(|start| start.saturating_add(total));
        let shown = match position {
            Some(Position::Both(shown, _)) => Some(shown),
            _ => start,
        };
        if let (true, Some(start), None) = (is_start, shown, stream.first) {
            let first = match stream.layout {
                _ if !is_sound => start,
                // Less than 0 means that the start is not for listening.
                _ => start.max(0).saturating_add(stream.skipped),
            };
            stream.first = Some((first, stream.time(first)));
        }

        if is_start && stream.video.is_some() {
            stream.origin = start.unwrap_or(0).min(0);
        }
        let mut from = start;
        let count = units.len();
        for (number, (unit, details)) in units.into_iter().zip(all).enumerate() {
            let start = details.start.or(from);
            let length = details.units;
            from = from.map(|from| from.saturating_add(length.unwrap_or(0)));
            let after = from;
            let mut data = unit.data;
            data.truncate(data.len() - details.trailer.min(data.len()));
            data.drain(..details.header.min(data.len()));
            if data.is_empty() || details.is_empty {
                // Such a picture is the same as the one before it. In OGM it can also
                // stand for one that came early.
                if let Some((video, _)) = &mut stream.video {
                    video.skip();
                }
                continue;
            }
            let mut packet = Packet {
                track: 0,
                time: start.map(|start| stream.time(start)),
                decode_time: None,
                duration: length
                    .map(|length| duration(stream.rate, length))
                    .filter(|_| length > Some(0) || is_vorbis),
                trim_start: 0,
                trim_end: 0,
                is_key: details.is_key,
                is_damaged: unit.is_damaged,
                offset: unit.place,
                data,
            };
            if let (Some(Position::Both(shown, decoded)), true) = (position, number == count - 1) {
                packet.time = Some(stream.time(shown));
                packet.decode_time = (shown != decoded).then(|| stream.time(decoded));
            }
            if let (true, Some(start), Some(length)) = (is_sound, start, length) {
                // How many units before the first one that is for listening, and after
                // the last one.
                let first = stream.first.map_or(0, |(first, _)| first);
                let early = first.saturating_sub(start).clamp(0, length);
                packet.trim_start = duration(stream.rate, early);
                let end = self.next.unwrap_or(0) - trim;
                let late = after.map_or(0, |after| after.saturating_sub(end));
                if trim > 0 {
                    packet.trim_end = duration(stream.rate, late.clamp(0, length - early));
                }
            }
            if let Some(framer) = &mut self.framer {
                framer.start(Mark {
                    // This can be negative.
                    presentation: packet.time.map(|time| time as u64),
                    offset: packet.offset,
                    ..Mark::default()
                });
                framer.push(&packet.data);
                if packet.is_damaged {
                    framer.gap();
                }
                self.take_frames(packets);
            } else if let (Some((video, clock)), Some(start)) = (&mut stream.video, start) {
                let count = packets.len();
                let place = start.saturating_sub(stream.origin).max(0) as u64;
                video.push(packet, place, clock, packets);
                move_times(&mut packets[count..], stream.rate.time(stream.origin));
            } else {
                packets.push(packet);
            }
        }
        if trim > 0 {
            self.next = self.next.map(|next| next - trim);
        }
    }

    /// Takes what the framer has found.
    fn take_frames(&mut self, packets: &mut Vec<Packet>) {
        while let Some(frame) = self.framer.as_mut().and_then(Framer::next_frame) {
            let time = frame.presentation.map(|time| time as i64);
            packets.push(Packet {
                track: 0,
                time: time.map(|time| time.saturating_add(frame.delay)),
                decode_time: None,
                duration: frame.duration,
                trim_start: 0,
                trim_end: 0,
                is_key: frame.is_key,
                is_damaged: frame.is_damaged,
                offset: frame.offset,
                data: frame.data,
            });
        }
    }
}
