//! Y4M (YUV4MPEG2), which has uncompressed pictures.
//!
//! A line of text describes all of them. Each picture has a short line before it, and
//! nothing says how large it is, or when it is shown: that follows from the size and
//! the frame rate.

use std::io::{Read, Seek};

use crate::frames::reduced;
use crate::source::Source;
use crate::{Codec, Error, Packet, Result, Track, VideoInfo};

const START: &[u8] = b"YUV4MPEG2";
const FRAME: &[u8] = b"FRAME";

/// No line is longer.
const MAX_LINE: usize = 4096;

/// How many pictures are shown in a second if the file does not tell.
const USUAL_RATE: (u32, u32) = (25, 1);

pub(crate) fn detect(start: &[u8]) -> bool {
    let rest = start.strip_prefix(START);
    rest.is_some_and(|rest| matches!(rest.first(), Some(b' ' | b'\n')))
}

/// How the samples of a picture are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    /// How often to halve the width and height for the size of the colors, or `None`
    /// without colors.
    colors: Option<(u32, u32)>,
    has_alpha: bool,
    bits: u8,
}

impl Layout {
    /// Reads a name such as `420p10`.
    fn parse(name: &str) -> Option<Layout> {
        let (colors, rest) = match name.split_at_checked(3)? {
            ("420", rest) => (Some((1, 1)), rest),
            ("422", rest) => (Some((1, 0)), rest),
            ("440", rest) => (Some((0, 1)), rest),
            ("411", rest) => (Some((2, 0)), rest),
            ("444", rest) => (Some((0, 0)), rest),
            _ => (None, name.strip_prefix("mono")?),
        };
        let has_alpha = rest == "alpha" && colors == Some((0, 0));
        let depth = match colors {
            Some(_) => rest.strip_prefix('p'),
            None => Some(rest).filter(|rest| !rest.is_empty()),
        };
        let bits = match rest {
            // These only differ in where exactly the colors are.
            "" | "jpeg" | "mpeg2" | "paldv" => 8,
            _ if has_alpha => 8,
            _ => depth?.parse().ok().filter(|bits| (8..=16).contains(bits))?,
        };
        Some(Layout {
            colors,
            has_alpha,
            bits,
        })
    }

    /// The four letters that NUT and FFmpeg have for it.
    fn fourcc(&self) -> [u8; 4] {
        match (self.colors, self.has_alpha, self.bits) {
            (None, _, 8) => *b"Y800",
            (None, _, bits) => [b'Y', b'1', 0, bits],
            (Some((1, 1)), false, 8) => *b"I420",
            (Some((1, 0)), false, 8) => *b"422P",
            (Some((0, 1)), false, 8) => *b"440P",
            (Some((2, 0)), false, 8) => *b"411P",
            (Some((0, 0)), false, 8) => *b"444P",
            (Some((x, y)), has_alpha, bits) => {
                let planes = if has_alpha { b'4' } else { b'3' };
                let halved = (x * 10 + y) as u8;
                [b'Y', planes, halved, bits]
            }
        }
    }

    /// How many bytes a picture has.
    fn size(&self, width: u32, height: u32) -> Option<u64> {
        let plane = |x: u32, y: u32| {
            let width = u64::from(width).div_ceil(1 << x);
            width.checked_mul(u64::from(height).div_ceil(1 << y))
        };
        let mut samples = plane(0, 0)?;
        if let Some((x, y)) = self.colors {
            samples = samples.checked_add(plane(x, y)?.checked_mul(2)?)?;
        }
        if self.has_alpha {
            samples = samples.checked_add(plane(0, 0)?)?;
        }
        samples.checked_mul(if self.bits > 8 { 2 } else { 1 })
    }
}

/// What the first line says.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Header {
    info: VideoInfo,
    layout: Layout,
    /// How many pictures there are in how many seconds.
    rate: (u32, u32),
}

impl Header {
    fn parse(line: &[u8]) -> Result<Header> {
        let line = String::from_utf8_lossy(line);
        let mut size = (0, 0);
        let mut rate = None;
        let mut pixel_aspect = None;
        let mut layout = None;
        let mut old_layout = None;
        let pair = |text: &str| {
            let (first, second) = text.split_once(':')?;
            let pair = (first.parse().ok()?, second.parse().ok()?);
            // 0:0 stands for something unknown.
            (pair.0 > 0 && pair.1 > 0).then(|| reduced(pair))
        };
        for part in line.split(' ').skip(1) {
            let mut letters = part.chars();
            let kind = letters.next();
            let value = letters.as_str();
            match kind {
                Some('W') => size.0 = value.parse().unwrap_or(0),
                Some('H') => size.1 = value.parse().unwrap_or(0),
                Some('F') => rate = pair(value),
                Some('A') => pixel_aspect = pair(value),
                Some('C') => layout = Some(value.to_owned()),
                // From before there was `C`.
                Some('X') => {
                    let value = value.strip_prefix("YSCSS=");
                    old_layout = old_layout.or(value.map(str::to_ascii_lowercase));
                }
                _ => {}
            }
        }
        if size.0 == 0 || size.1 == 0 {
            return Err(Error::Invalid("the pictures have no size"));
        }
        let layout = layout.or(old_layout);
        let layout = Layout::parse(layout.as_deref().unwrap_or("420"));
        Ok(Header {
            info: VideoInfo {
                width: size.0,
                height: size.1,
                pixel_aspect,
            },
            layout: layout.ok_or(Error::Unsupported("the layout of the pixels"))?,
            rate: rate.unwrap_or(USUAL_RATE),
        })
    }
}

/// Where a picture is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    /// How many pictures come before it.
    number: u64,
    /// Where its line starts.
    offset: u64,
    /// Where it starts itself, and how much of it is there.
    data: u64,
    size: u64,
}

pub(crate) struct Demuxer<R> {
    source: Source<R>,
    track: Track,
    rate: (u32, u32),
    /// How many bytes a picture has.
    size: u64,
    /// Where the line of the first one starts, and how long that is.
    first: u64,
    line: u64,
    /// Where all pictures are, if they are not at equal distances.
    places: Option<Vec<Place>>,
    /// How many places there are.
    count: u64,
    next: u64,
    is_selected: bool,
}

impl<R: Read + Seek> Demuxer<R> {
    pub fn open(mut source: Source<R>) -> Result<Demuxer<R>> {
        let line = read_line(&mut source, 0)?;
        let line = line.ok_or(Error::Invalid("the first line does not end"))?;
        let header = Header::parse(&line)?;
        let size = header.layout.size(header.info.width, header.info.height);
        let size = size.filter(|&size| size <= u32::MAX.into());
        let mut demuxer = Demuxer {
            source,
            rate: header.rate,
            size: size.ok_or(Error::Invalid("the pictures are too large"))?,
            first: line.len() as u64 + 1,
            line: 0,
            places: None,
            count: 0,
            next: 0,
            is_selected: true,
            track: Track {
                codec: Codec::Uncompressed,
                fourcc: Some(header.layout.fourcc()),
                video: Some(header.info),
                config: Some(line),
                ..Track::default()
            },
        };
        demuxer.find_places()?;
        Ok(demuxer)
    }

    /// Finds out if all pictures are at equal distances, or else where they are.
    fn find_places(&mut self) -> Result<()> {
        let left = self.source.length().saturating_sub(self.first);
        if let Some(line) = self.frame_line(self.first)? {
            self.line = line;
            self.count = left.div_ceil(line + self.size);
            let last = self.regular_place(self.count - 1);
            if self.frame_line(last.offset)? == Some(line) {
                return Ok(());
            }
            // Only a part of the line may be left.
            let is_cut = self.source.length() - last.offset < line;
            if is_cut && self.count > 1 {
                let last = self.regular_place(self.count - 2);
                if self.frame_line(last.offset)? == Some(line) {
                    self.count -= 1;
                    return Ok(());
                }
            }
        }
        self.search_places()
    }

    /// Goes through the whole file.
    fn search_places(&mut self) -> Result<()> {
        let mut places: Vec<Place> = Vec::new();
        let mut position = self.first;
        // Where the next one should be.
        let mut expected = self.first;
        while let Some(offset) = self.find_frame(position)? {
            let Some(line) = self.frame_line(offset)? else {
                position = offset + 1;
                continue;
            };
            let mut number = 0;
            if let Some(last) = places.last_mut() {
                let distance = line + self.size;
                let missing = offset.saturating_sub(expected) + distance / 2;
                number = last.number + 1 + missing / distance;
                last.size = last.size.min(offset - last.data);
            }
            let data = offset + line;
            let size = self.size.min(self.source.length() - data);
            places.push(Place {
                number,
                offset,
                data,
                size,
            });
            // If something is missing, the next one starts earlier.
            expected = data + self.size;
            // Another file can follow.
            if let Some(line) = read_line(&mut self.source, expected)? {
                if detect(&[&line[..], b"\n"].concat()) {
                    expected += line.len() as u64 + 1;
                }
            }
            let length = self.source.length();
            let is_followed = expected == length || self.frame_line(expected)?.is_some();
            position = if is_followed { expected } else { data };
        }
        self.count = places.len() as u64;
        self.places = Some(places);
        Ok(())
    }

    /// Finds the next `FRAME`, which may not be the start of a picture.
    fn find_frame(&mut self, from: u64) -> Result<Option<u64>> {
        let mut position = from;
        let mut data = vec![0; 64 << 10];
        loop {
            let count = self.source.read_at(position, &mut data)?;
            let mut windows = data[..count].windows(FRAME.len());
            if let Some(at) = windows.position(|window| window == FRAME) {
                return Ok(Some(position + at as u64));
            }
            if count < data.len() {
                return Ok(None);
            }
            position += (count - FRAME.len() + 1) as u64;
        }
    }

    /// The size of the line before a picture, if there is one at a position.
    fn frame_line(&mut self, position: u64) -> Result<Option<u64>> {
        // Most have nothing else.
        let mut start = [0; FRAME.len() + 1];
        let count = self.source.read_at(position, &mut start)?;
        if count < start.len() || !start.starts_with(FRAME) {
            return Ok(None);
        }
        Ok(match start[FRAME.len()] {
            b'\n' => Some(start.len() as u64),
            b' ' => read_line(&mut self.source, position)?.map(|line| line.len() as u64 + 1),
            _ => None,
        })
    }

    fn regular_place(&self, number: u64) -> Place {
        let offset = self.first + number * (self.line + self.size);
        let data = offset + self.line;
        Place {
            number,
            offset,
            data,
            size: self.size.min(self.source.length().saturating_sub(data)),
        }
    }

    fn place(&self, index: u64) -> Place {
        match &self.places {
            Some(places) => places[index as usize],
            None => self.regular_place(index),
        }
    }

    /// When a picture is shown.
    fn time(&self, number: u64) -> i64 {
        let (rate, seconds) = (u128::from(self.rate.0), u128::from(self.rate.1));
        let time = u128::from(number) * seconds * 1_000_000_000 + rate / 2;
        i64::try_from(time / rate).unwrap_or(i64::MAX)
    }

    pub fn tracks(&self) -> &[Track] {
        std::slice::from_ref(&self.track)
    }

    pub fn duration(&self) -> Option<i64> {
        let last = self.count.checked_sub(1)?;
        Some(self.time(self.place(last).number + 1))
    }

    pub fn select(&mut self, tracks: &[usize]) {
        self.is_selected = tracks.contains(&0);
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        while self.is_selected && self.next < self.count {
            let mut place = self.place(self.next);
            if self.places.is_none() && self.frame_line(place.offset)? != Some(self.line) {
                // The end of the file was fine, but not this.
                self.search_places()?;
                let places = self.places.iter().flatten();
                self.next = places.filter(|one| one.offset < place.offset).count() as u64;
                if self.next == self.count {
                    break;
                }
                place = self.place(self.next);
            }
            self.next += 1;
            if place.size == 0 {
                continue;
            }
            let mut data = vec![0; place.size as usize];
            let count = self.source.read_at(place.data, &mut data)?;
            data.truncate(count);
            let time = self.time(place.number);
            return Ok(Some(Packet {
                track: 0,
                time: Some(time),
                decode_time: None,
                duration: Some(self.time(place.number + 1) - time),
                trim_start: 0,
                trim_end: 0,
                is_key: true,
                is_damaged: (data.len() as u64) < self.size,
                offset: place.offset,
                data,
            }));
        }
        Ok(None)
    }

    pub fn seek(&mut self, time: i64) -> Result<()> {
        // The last one that is not later.
        let (mut low, mut high) = (0, self.count);
        while low < high {
            let middle = low + (high - low) / 2;
            match self.time(self.place(middle).number) <= time {
                true => low = middle + 1,
                false => high = middle,
            }
        }
        self.next = low.saturating_sub(1);
        Ok(())
    }
}

/// Reads a line, without its end.
fn read_line<R: Read + Seek>(source: &mut Source<R>, position: u64) -> Result<Option<Vec<u8>>> {
    let mut line = vec![0; MAX_LINE];
    let count = source.read_at(position, &mut line)?;
    let end = line[..count].iter().position(|&byte| byte == b'\n');
    Ok(end.map(|end| {
        line.truncate(end);
        line
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts() {
        for (name, fourcc, size) in [
            ("420", *b"I420", 15 + 2 * 6),
            ("420paldv", *b"I420", 15 + 2 * 6),
            ("422", *b"422P", 15 + 2 * 9),
            ("440", *b"440P", 15 + 2 * 10),
            ("411", *b"411P", 15 + 2 * 6),
            ("444", *b"444P", 45),
            ("444alpha", [b'Y', b'4', 0, 8], 60),
            ("420p10", [b'Y', b'3', 11, 10], 54),
            ("422p16", [b'Y', b'3', 10, 16], 66),
            ("444p9", [b'Y', b'3', 0, 9], 90),
            ("mono", *b"Y800", 15),
            ("mono12", [b'Y', b'1', 0, 12], 30),
        ] {
            let layout = Layout::parse(name).unwrap();
            assert_eq!(layout.fourcc(), fourcc, "{name}");
            assert_eq!(layout.size(5, 3), Some(size), "{name}");
        }
        for name in ["", "42", "420p", "420p99", "420alpha", "monojpegs", "555"] {
            assert_eq!(Layout::parse(name), None, "{name}");
        }
    }

    #[test]
    fn headers() {
        let parse = |line: &str| Header::parse(line.as_bytes());
        let header = parse("YUV4MPEG2 W4 H2 F30000:1001 It A128:117 C422 XYSCSS=420").unwrap();
        assert_eq!(header.rate, (30000, 1001));
        assert_eq!(header.info.pixel_aspect, Some((128, 117)));
        assert_eq!(header.layout.colors, Some((1, 0)));
        let header = parse("YUV4MPEG2 H2 W4 F0:0 A0:0 XYSCSS=420JPEG").unwrap();
        assert_eq!((header.info.width, header.info.height), (4, 2));
        assert_eq!((header.rate, header.info.pixel_aspect), (USUAL_RATE, None));
        assert!(parse("YUV4MPEG2 W4").is_err());
        assert!(parse("YUV4MPEG2 W4 H4 Cfoo").is_err());
    }
}
