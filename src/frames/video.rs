//! Divides video into pictures.
//!
//! All of these codecs have start codes: 0, 0, 1, and then a byte that tells
//! what follows. A picture consists of several such units.

use std::collections::VecDeque;

use super::{Buffer, Display, Frame, h264, h265, mpeg};
use crate::{Codec, VideoInfo};

/// What a unit is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Role {
    /// It comes before a picture. After a picture, it belongs to the next one.
    Header,
    /// The first part of a picture.
    Start,
    /// Another part of a picture.
    Picture,
    /// It belongs to what is before it.
    #[default]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Unit {
    pub role: Role,
    /// Whether decoding can start with the picture.
    pub is_key: bool,
    /// Whether this part of a picture needs no other picture.
    pub is_intra: bool,
    /// Whether the picture is shown before the one that is stored before it. Only
    /// for MPEG-1, MPEG-2 and MPEG-4 Part 2.
    pub is_bidirectional: bool,
    /// Whether the picture only says that nothing changes.
    pub is_empty: bool,
    /// If the picture is one of the two fields of a frame.
    pub field: Option<Field>,
    /// What is known so far about how the picture is shown.
    pub display: Option<Display>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Field {
    pub is_bottom: bool,
    /// The other field of the frame has the same number.
    pub frame: u32,
}

/// Reads the units of a codec. They are without `0, 0, 1`.
enum Parser {
    H264(Box<h264::Parser>),
    Hevc(h265::Hevc),
    Vvc(h265::Vvc),
    /// MPEG-1 and MPEG-2.
    Mpeg(mpeg::Mpeg),
    Mpeg4(mpeg::Mpeg4),
    Vc1(mpeg::Vc1),
}

impl Parser {
    fn new(codec: Codec) -> Option<Parser> {
        Some(match codec {
            Codec::H264 => Parser::H264(Box::default()),
            Codec::Hevc => Parser::Hevc(h265::Hevc::default()),
            Codec::Vvc => Parser::Vvc(h265::Vvc),
            Codec::Mpeg1Video | Codec::Mpeg2Video => Parser::Mpeg(mpeg::Mpeg::default()),
            Codec::Mpeg4Video => Parser::Mpeg4(mpeg::Mpeg4::default()),
            Codec::Vc1 => Parser::Vc1(mpeg::Vc1::default()),
            _ => return None,
        })
    }

    fn unit(&mut self, data: &[u8]) -> Unit {
        match self {
            Parser::H264(parser) => parser.unit(data),
            Parser::Hevc(parser) => parser.unit(data),
            Parser::Vvc(parser) => parser.unit(data),
            Parser::Mpeg(parser) => parser.unit(data),
            Parser::Mpeg4(parser) => parser.unit(data),
            Parser::Vc1(parser) => parser.unit(data),
        }
    }

    fn has_nal_units(&self) -> bool {
        matches!(self, Parser::H264(_) | Parser::Hevc(_) | Parser::Vvc(_))
    }

    fn info(&self) -> Option<&VideoInfo> {
        match self {
            Parser::H264(parser) => parser.info.as_ref(),
            Parser::Hevc(parser) => parser.info.as_ref(),
            Parser::Vvc(_) => None,
            Parser::Mpeg(parser) => parser.info.as_ref(),
            Parser::Mpeg4(parser) => parser.info.as_ref(),
            Parser::Vc1(parser) => parser.info.as_ref(),
        }
    }
}

pub(super) struct VideoFramer {
    parser: Parser,
    pub buffer: Buffer,
    /// Where the unit starts that is not complete, with its start code.
    unit: Option<usize>,
    /// How far start codes were searched for.
    searched: usize,
    /// What is known about the picture at the start of the buffer.
    picture: Option<Picture>,
    /// The first field of a frame, which waits for the second one.
    field: Option<(Frame, Field)>,
}

#[derive(Default)]
struct Picture {
    /// Whether there is more than headers.
    has_started: bool,
    is_key: bool,
    is_intra: bool,
    field: Option<Field>,
    display: Option<Display>,
    /// Where its first start code is, which may be after a zero.
    start: usize,
}

/// A picture in data that has only whole ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct StoredPicture {
    /// Where it ends.
    pub end: usize,
    pub is_key: bool,
    pub is_intra: bool,
    /// As in `Unit`.
    pub is_bidirectional: bool,
    pub is_empty: bool,
}

/// Looks at pictures that the container divides already.
pub(crate) struct Pictures(Parser);

impl Pictures {
    pub fn new(codec: Codec) -> Option<Pictures> {
        Parser::new(codec).map(Pictures)
    }

    /// Finds the pictures in some data. The last one ends with the data.
    pub fn find(&mut self, data: &[u8]) -> Vec<StoredPicture> {
        let mut found: Vec<StoredPicture> = Vec::new();
        // Whether something for the next picture has come.
        let mut is_new = true;
        let mut next = find_start_code(data, 0);
        while let Some(start) = next {
            next = find_start_code(data, start + 3);
            let end = next.unwrap_or(data.len());
            let unit = self.0.unit(&data[start + 3..end]);
            if matches!(unit.role, Role::Header | Role::Start) && !is_new {
                is_new = true;
                if let Some(last) = found.last_mut() {
                    last.end = start;
                }
            }
            if unit.role == Role::Start && is_new {
                is_new = false;
                found.push(StoredPicture {
                    end: data.len(),
                    is_key: unit.is_key,
                    is_intra: unit.is_intra,
                    is_bidirectional: unit.is_bidirectional,
                    is_empty: unit.is_empty,
                });
            }
        }
        if let Some(last) = found.last_mut() {
            last.end = data.len();
        }
        found
    }

    pub fn info(&self) -> Option<&VideoInfo> {
        self.0.info()
    }

    /// Whether H.264 has its pictures in the order in which they are shown.
    pub fn is_in_order(&self) -> bool {
        matches!(&self.0, Parser::H264(parser) if parser.is_in_order)
    }
}

/// Damaged streams must not fill the memory.
const MAX_PICTURE: usize = 128 << 20;

/// Finds the next 0, 0, 1.
pub(super) fn find_start_code(data: &[u8], mut from: usize) -> Option<usize> {
    while let Some(&[first, second, third]) = data.get(from..from + 3) {
        match (first, second, third) {
            (0, 0, 1) => return Some(from),
            (_, _, 2..) => from += 3,
            (_, 1.., _) => from += 2,
            _ => from += 1,
        }
    }
    None
}

impl VideoFramer {
    pub fn new(codec: Codec) -> Option<VideoFramer> {
        Some(VideoFramer {
            parser: Parser::new(codec)?,
            buffer: Buffer::default(),
            unit: None,
            searched: 0,
            picture: None,
            field: None,
        })
    }

    pub fn info(&self) -> Option<&VideoInfo> {
        self.parser.info()
    }

    pub fn push(&mut self, data: &[u8], frames: &mut VecDeque<Frame>) {
        self.buffer.push(data);
        while let Some(at) = find_start_code(self.buffer.data(), self.searched) {
            self.searched = at + 3;
            self.finish_unit(at, frames);
            // What came before may be gone.
            self.unit = Some(self.searched - 3);
        }
        // A start code may have begun.
        let size = self.buffer.data().len();
        self.searched = self.searched.max(size.saturating_sub(2));
        if self.unit.is_none() {
            // The zero before it can be needed too.
            self.skip(self.searched.saturating_sub(1));
        } else if size > MAX_PICTURE {
            self.end(frames);
        }
    }

    /// Takes the last picture.
    pub fn end(&mut self, frames: &mut VecDeque<Frame>) {
        let end = self.buffer.data().len();
        self.finish_unit(end, frames);
        self.unit = None;
        let end = self.buffer.data().len();
        if self
            .picture
            .as_ref()
            .is_some_and(|picture| picture.has_started)
        {
            self.take(end, frames);
        }
        frames.extend(self.field.take().map(|(frame, _)| frame));
        self.picture = None;
        self.buffer.clear();
        self.searched = 0;
    }

    /// Looks at the unit that ends at a position. If it starts a new picture,
    /// this takes the one before it, and all positions change.
    fn finish_unit(&mut self, end: usize, frames: &mut VecDeque<Frame>) {
        let Some(start) = self.unit else {
            return;
        };
        let data = self.buffer.data();
        let unit = self.parser.unit(&data[start + 3..end]);
        let is_new = match (&self.picture, unit.role) {
            (None, Role::Header | Role::Start) => true,
            (Some(picture), Role::Header | Role::Start) => picture.has_started,
            _ => false,
        };
        if is_new {
            // NAL units can have another zero before the start code. In the other
            // codecs, it belongs to what is before it.
            let has_zero = start > 0
                && data[start - 1] == 0
                && self.parser.has_nal_units()
                && !self.buffer.has_mark_at(start);
            let from = start - usize::from(has_zero);
            match self.picture {
                Some(_) => self.take(from, frames),
                None => self.skip(from),
            }
            self.picture = Some(Picture {
                is_intra: true,
                start: usize::from(has_zero),
                ..Picture::default()
            });
        }
        let Some(picture) = &mut self.picture else {
            // Nothing can be done with a picture without its start.
            self.skip(end.saturating_sub(1));
            return;
        };
        picture.is_key |= unit.is_key;
        picture.field = unit.field.or(picture.field);
        picture.display = unit.display.or(picture.display);
        if matches!(unit.role, Role::Start | Role::Picture) {
            picture.has_started = true;
            picture.is_intra &= unit.is_intra;
        }
    }

    fn skip(&mut self, count: usize) {
        self.buffer.skip(count);
        self.searched -= count.min(self.searched);
    }

    fn take(&mut self, end: usize, frames: &mut VecDeque<Frame>) {
        let picture = self.picture.take().unwrap_or_default();
        let mark = self.buffer.mark_at(picture.start.min(end));
        let position = self.buffer.position();
        let (data, is_damaged) = self.buffer.take(end);
        self.searched -= end.min(self.searched);
        let frame = Frame {
            is_key: picture.is_key || (picture.is_intra && mark.is_random_access),
            is_damaged,
            position,
            display: picture.display,
            ..Frame::new(mark, data)
        };
        if let Some((mut first, field)) = self.field.take() {
            let is_other = picture.field.is_some_and(|second| {
                second.frame == field.frame && second.is_bottom != field.is_bottom
            });
            if is_other {
                first.data.extend(frame.data);
                first.is_damaged |= frame.is_damaged;
                frames.push_back(first);
                return;
            }
            frames.push_back(first);
        }
        match picture.field {
            Some(field) => self.field = Some((frame, field)),
            None => frames.push_back(frame),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Mark;
    use super::*;

    #[test]
    fn start_codes() {
        let data = [0, 0, 0, 1, 5, 0, 0, 2, 0, 0, 1, 0, 0, 1, 0, 0];
        let mut found = Vec::new();
        let mut from = 0;
        while let Some(at) = find_start_code(&data, from) {
            found.push(at);
            from = at + 1;
        }
        assert_eq!(found, [1, 8, 11]);
    }

    /// MPEG-2: an I-frame, a B-frame, and a frame of two fields.
    fn stream() -> (Vec<u8>, Vec<usize>) {
        let picture = |number: u8, kind: u8| vec![0, 0, 1, 0, number, kind << 3, 0];
        let extension = |structure: u8| vec![0, 0, 1, 0xb5, 0x80, 0, structure];
        let slice = vec![0, 0, 1, 1, 77, 78, 79];
        let sequence = vec![0, 0, 1, 0xb3, 0x2d, 0x02, 0x40, 0x33, 0, 0, 0, 0];
        let details = vec![0, 0, 1, 0xb5, 0x14, 0x80, 0, 1, 0, 0];
        let frames = [
            [
                sequence,
                details,
                picture(0, 1),
                extension(3),
                slice.clone(),
                slice.clone(),
            ]
            .concat(),
            [picture(1, 3), extension(3), slice.clone()].concat(),
            [
                [picture(2, 2), extension(1), slice.clone()].concat(),
                [picture(2, 2), extension(2), slice.clone()].concat(),
            ]
            .concat(),
        ];
        (frames.concat(), frames.iter().map(Vec::len).collect())
    }

    #[test]
    fn pictures_and_fields() {
        let (data, sizes) = stream();
        for part in 1..data.len() {
            let mut framer = VideoFramer::new(Codec::Mpeg2Video).unwrap();
            let mut frames = VecDeque::new();
            for data in data.chunks(part) {
                framer.push(data, &mut frames);
            }
            framer.end(&mut frames);
            let found: Vec<_> = frames.iter().map(|frame| frame.data.len()).collect();
            assert_eq!(found, sizes, "{part}");
            let keys: Vec<_> = frames.iter().map(|frame| frame.is_key).collect();
            assert_eq!(keys, [true, false, false]);
            let info = framer.info().unwrap();
            assert_eq!((info.width, info.height), (720, 576));
            assert_eq!(info.pixel_aspect, Some((64, 45)));
        }
    }

    #[test]
    fn times_and_gaps() {
        let (data, sizes) = stream();
        let mut framer = VideoFramer::new(Codec::Mpeg2Video).unwrap();
        let mut frames = VecDeque::new();
        // The second mark is in the middle of the first picture, and the third
        // one at the start of the last.
        let marks = [0, 20, sizes[0] + sizes[1], data.len()];
        for (index, range) in marks.windows(2).enumerate() {
            framer.buffer.mark(Mark {
                presentation: Some(index as u64),
                offset: index as u64 * 188,
                ..Mark::default()
            });
            if index == 2 {
                framer.buffer.gap();
            }
            framer.push(&data[range[0]..range[1]], &mut frames);
        }
        framer.end(&mut frames);
        let times: Vec<_> = frames.iter().map(|frame| frame.presentation).collect();
        assert_eq!(times, [Some(0), Some(1), Some(2)]);
        let offsets: Vec<_> = frames.iter().map(|frame| frame.offset).collect();
        assert_eq!(offsets, [0, 188, 376]);
        let damaged: Vec<_> = frames.iter().map(|frame| frame.is_damaged).collect();
        assert_eq!(damaged, [false, true, false]);
    }
}
