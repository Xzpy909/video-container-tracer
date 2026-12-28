//! The packets of NUT that are not frames, and what the headers say.

use std::io::{Read, Seek};

use crate::Result;
use crate::ogg::checksum;
use crate::source::Source;

/// What the file starts with.
pub(super) const ID: &[u8] = b"nut/multimedia container\0";

/// Kinds of packets that start with eight bytes of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Main,
    Stream,
    /// Reading can start at these.
    Sync,
    Index,
    Info,
}

impl Kind {
    /// Tells it from the start of the packet.
    pub fn of(start: &[u8]) -> Option<Kind> {
        Some(match start.get(..8)? {
            b"NM\x7a\x56\x1f\x5f\x04\xad" => Kind::Main,
            b"NS\x11\x40\x5b\xf2\xf9\xdb" => Kind::Stream,
            b"NK\xe4\xad\xee\xca\x45\x69" => Kind::Sync,
            b"NX\xdd\x67\x2f\x23\xe6\x4e" => Kind::Index,
            b"NI\xab\x68\xb5\x96\xba\x78" => Kind::Info,
            _ => return None,
        })
    }
}

/// Reads numbers and text.
pub(super) struct Fields<'a> {
    data: &'a [u8],
    pub at: usize,
}

impl<'a> Fields<'a> {
    pub fn new(data: &'a [u8]) -> Fields<'a> {
        Fields { data, at: 0 }
    }

    pub fn is_at_end(&self) -> bool {
        self.at >= self.data.len()
    }

    /// A number in parts of 7 bits.
    pub fn number(&mut self) -> Option<u64> {
        let mut value = 0u64;
        loop {
            let byte = *self.data.get(self.at)?;
            self.at += 1;
            if value >> 57 != 0 {
                return None;
            }
            value = value << 7 | u64::from(byte & 127);
            if byte & 128 == 0 {
                return Some(value);
            }
        }
    }

    pub fn number_below(&mut self, end: u64) -> Option<u64> {
        self.number().filter(|&number| number < end)
    }

    /// A number that can be negative.
    pub fn signed(&mut self) -> Option<i64> {
        let code = i64::try_from(self.number()?).ok()?.checked_add(1)?;
        Some(if code & 1 == 1 {
            -(code >> 1)
        } else {
            code >> 1
        })
    }

    pub fn bytes(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(count)?;
        let bytes = self.data.get(self.at..end)?;
        self.at = end;
        Some(bytes)
    }

    /// Bytes with their number before them.
    pub fn sized(&mut self) -> Option<&'a [u8]> {
        let count = self.number()?;
        self.bytes(usize::try_from(count).ok()?)
    }

    fn text(&mut self) -> Option<String> {
        self.sized()
            .map(|text| String::from_utf8_lossy(text).into_owned())
    }

    /// Something with a name, as in the information about tracks and next to frames.
    pub fn named(&mut self) -> Option<(String, Value)> {
        let name = self.text()?;
        let value = match self.signed()? {
            -1 => Value::Text(self.text()?),
            -2 => {
                // What kind of data it is.
                self.sized()?;
                self.sized()?;
                Value::Other
            }
            -4 => {
                self.number()?;
                Value::Other
            }
            // A signed number, or a fraction.
            ..=-3 => {
                self.signed()?;
                Value::Other
            }
            number => Value::Number(number),
        };
        Some((name, value))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Value {
    Text(String),
    Number(i64),
    Other,
}

/// A packet that is not a frame.
pub(super) struct Block {
    pub contents: Vec<u8>,
    pub end: u64,
}

/// Reads the packet at a position. Returns `None` if it is damaged.
pub(super) fn block<R: Read + Seek>(source: &mut Source<R>, at: u64) -> Result<Option<Block>> {
    let mut start = [0; 32];
    let count = source.read_at(at, &mut start)?;
    let start = &start[..count];
    let Some(kind) = Kind::of(start) else {
        return Ok(None);
    };
    let mut fields = Fields::new(start);
    fields.at = 8;
    let Some(size) = fields.number() else {
        return Ok(None);
    };
    // Large ones have a checksum for the size too.
    if size > 4096 {
        fields.at += 4;
        if start.get(..fields.at).is_none_or(|all| checksum(all) != 0) {
            return Ok(None);
        }
    }
    let from = at + fields.at as u64;
    let end = from.checked_add(size);
    let Some(end) = end.filter(|&end| size >= 4 && end <= source.length()) else {
        return Ok(None);
    };
    // This can be large, and nothing here needs it.
    if kind == Kind::Index {
        let contents = Vec::new();
        return Ok(Some(Block { contents, end }));
    }
    let mut contents = vec![0; size as usize];
    let count = source.read_at(from, &mut contents)?;
    if count < contents.len() || checksum(&contents) != 0 {
        return Ok(None);
    }
    contents.truncate(count - 4);
    Ok(Some(Block { contents, end }))
}

/// Finds the next packet of some kinds that is not damaged, between two positions.
pub(super) fn find<R: Read + Seek>(
    source: &mut Source<R>,
    from: u64,
    end: u64,
    is_wanted: impl Fn(Kind) -> bool,
) -> Result<Option<(u64, Kind, Block)>> {
    const PART: usize = 32 << 10;
    let mut position = from;
    let mut data = vec![0; PART + 7];
    while position < end {
        let count = source.read_at(position, &mut data)?;
        for (at, start) in data[..count].windows(8).enumerate() {
            let place = position + at as u64;
            if start[0] != b'N' {
                continue;
            }
            let Some(kind) = Kind::of(start).filter(|&kind| is_wanted(kind)) else {
                continue;
            };
            if place >= end {
                return Ok(None);
            }
            if let Some(block) = block(source, place)? {
                return Ok(Some((place, kind, block)));
            }
        }
        if count < data.len() {
            break;
        }
        position += PART as u64;
    }
    Ok(None)
}

/// Whether a file is from before the format was finished, by its start.
pub(super) fn old_version(start: &[u8]) -> bool {
    let header = start.strip_prefix(ID);
    let Some(header) = header.filter(|header| Kind::of(header) == Some(Kind::Main)) else {
        return false;
    };
    let mut fields = Fields::new(header);
    fields.at = 8;
    fields.number();
    fields.number().is_some_and(|version| version < 3)
}

/// What the first byte of a frame stands for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Code {
    pub flags: u64,
    pub stream: usize,
    pub multiplier: u64,
    pub size: u64,
    /// How much later it is than the one before.
    pub step: i64,
    pub reserved: u64,
    /// Which bytes are left out at the start of the frame.
    pub elided: usize,
}

/// The main header.
#[derive(Debug, Default)]
pub(super) struct Main {
    pub streams: usize,
    /// How far a frame can be from the place where reading starts.
    pub max_distance: u64,
    /// How long the units of time are, in seconds as fractions.
    pub time_bases: Vec<(u32, u32)>,
    /// For each byte, except for those that no frame starts with.
    pub codes: Vec<Option<Code>>,
    /// Bytes that many frames start with. The first entry is empty.
    pub elided: Vec<Vec<u8>>,
    /// Whether reading can only start at the start of the file.
    pub is_pipe: bool,
}

/// No file has more.
const MAX_STREAMS: u64 = 256;

impl Main {
    /// The version, which comes first.
    pub fn version(contents: &[u8]) -> Option<u64> {
        Fields::new(contents).number()
    }

    pub fn parse(contents: &[u8]) -> Option<Main> {
        let mut fields = Fields::new(contents);
        let version = fields.number()?;
        if version > 3 {
            // The minor version.
            fields.number()?;
        }
        let streams = fields.number_below(MAX_STREAMS + 1)?;
        let mut main = Main {
            streams: streams as usize,
            max_distance: fields.number()?.min(65536),
            elided: vec![Vec::new()],
            ..Main::default()
        };
        for _ in 0..fields.number()? {
            let mut part = || fields.number_below(1 << 31).filter(|&number| number > 0);
            main.time_bases.push((part()? as u32, part()? as u32));
        }
        main.codes = codes(&mut fields)?;
        if !fields.is_at_end() {
            for _ in 0..fields.number_below(128)? {
                main.elided.push(fields.sized()?.to_vec());
            }
        }
        if version > 3 && !fields.is_at_end() {
            main.is_pipe = fields.number()? & 2 != 0;
        }
        let is_valid = |code: &Code| code.stream < main.streams && code.elided < main.elided.len();
        let is_valid = main.codes.iter().flatten().all(is_valid);
        (is_valid && streams > 0 && !main.time_bases.is_empty()).then_some(main)
    }
}

/// Reads what each byte stands for. The same values for several bytes are only there
/// once.
fn codes(fields: &mut Fields) -> Option<Vec<Option<Code>>> {
    let mut codes = Vec::with_capacity(256);
    let mut last = Code {
        multiplier: 1,
        ..Code::default()
    };
    while codes.len() < 256 {
        last.flags = fields.number()?;
        let count = fields.number()?;
        // These are 0 again if they are not there. The others stay the same.
        (last.size, last.reserved) = (0, 0);
        let mut repeated = None;
        for field in 0..count {
            match field {
                0 => last.step = fields.signed()?,
                1 => last.multiplier = fields.number_below(1 << 32)?,
                2 => last.stream = usize::try_from(fields.number()?).ok()?,
                3 => last.size = fields.number_below(1 << 32)?,
                4 => last.reserved = fields.number()?,
                5 => repeated = Some(fields.number()?),
                7 => last.elided = usize::try_from(fields.number()?).ok()?,
                _ => {
                    fields.number()?;
                }
            }
        }
        let repeated = match repeated {
            Some(repeated) => repeated,
            None => last.multiplier.checked_sub(last.size)?,
        };
        if repeated == 0 {
            return None;
        }
        for number in 0..repeated {
            // The headers start with this.
            if codes.len() == usize::from(b'N') {
                codes.push(None);
            }
            if codes.len() == 256 {
                return None;
            }
            codes.push((last.flags & 1 << 13 == 0).then(|| Code {
                size: last.size + number,
                ..last.clone()
            }));
        }
    }
    Some(codes)
}

/// The header of a stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Stream {
    pub number: usize,
    /// 0 for video, 1 for sound, 2 for subtitles and 3 for something else.
    pub class: u64,
    pub tag: Vec<u8>,
    pub time_base: usize,
    /// How many bits of the time are in most frames.
    pub time_bits: u32,
    /// How much the time can change from one frame to the next.
    pub max_step: u64,
    pub config: Vec<u8>,
    /// Width, height, and those of a pixel. For sound, the sample rate as a fraction
    /// and the number of channels.
    pub details: [u64; 4],
}

impl Stream {
    pub fn parse(contents: &[u8], main: &Main) -> Option<Stream> {
        let mut fields = Fields::new(contents);
        let mut stream = Stream {
            number: fields.number_below(main.streams as u64)? as usize,
            class: fields.number()?,
            tag: fields.sized()?.to_vec(),
            time_base: fields.number_below(main.time_bases.len() as u64)? as usize,
            time_bits: fields.number_below(16)? as u32,
            max_step: fields.number()?,
            ..Stream::default()
        };
        // How many frames wait for others, and flags.
        fields.number()?;
        fields.number()?;
        stream.config = fields.sized()?.to_vec();
        let count = match stream.class {
            0 => 4,
            1 => 3,
            _ => 0,
        };
        for detail in &mut stream.details[..count] {
            *detail = fields.number()?;
        }
        Some(stream)
    }
}

/// What the file tells about a stream, with names. Returns its number too.
pub(super) fn info(contents: &[u8]) -> Option<(usize, Vec<(String, String)>)> {
    let mut fields = Fields::new(contents);
    // 0 stands for the whole file.
    let stream = usize::try_from(fields.number()?).ok()?.checked_sub(1)?;
    let chapter = fields.signed()?;
    fields.number()?;
    fields.number()?;
    if chapter != 0 {
        return None;
    }
    let mut found = Vec::new();
    for _ in 0..fields.number()? {
        match fields.named() {
            Some((name, Value::Text(text))) => found.push((name, text)),
            Some(_) => {}
            None => break,
        }
    }
    Some((stream, found))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        let mut fields = Fields::new(&[0x81, 0, 5, 4, 0, 1, 2, b'a', b'b', 0xff]);
        assert_eq!(fields.number(), Some(128));
        assert_eq!(fields.signed(), Some(3));
        assert_eq!(fields.signed(), Some(-2));
        assert_eq!(fields.signed(), Some(0));
        assert_eq!(fields.signed(), Some(1));
        assert_eq!(fields.sized(), Some(&b"ab"[..]));
        assert_eq!(fields.number(), None);
        let mut data = [0xff; 12];
        data[11] = 0;
        assert_eq!(Fields::new(&data).number(), None);
    }

    #[test]
    fn codes_of_frames() {
        // No frame, then four sizes, and the rest with a count.
        let mut data = vec![0xc0, 0, 0, 0x20, 4, 1, 4, 1, 0];
        data.extend([1, 6, 3, 1, 0, 9, 2, 0x81, 0x7a]);
        let codes = codes(&mut Fields::new(&data)).unwrap();
        assert_eq!((codes.len(), &codes[0]), (256, &None));
        let code = codes[3].as_ref().unwrap();
        assert_eq!((code.flags, code.stream, code.size), (0x20, 1, 2));
        assert_eq!((code.step, code.multiplier), (1, 4));
        assert_eq!(codes[usize::from(b'N')], None);
        let code = codes[255].as_ref().unwrap();
        assert_eq!((code.flags, code.stream, code.step), (1, 0, 2));
        assert_eq!((code.size, code.reserved), (9 + 249, 2));
        // One more than there are bytes.
        *data.last_mut().unwrap() += 1;
        assert_eq!(super::codes(&mut Fields::new(&data)), None);
    }
}
