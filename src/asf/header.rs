//! The header of ASF: what the streams are, and what is said about them.

use crate::language;
use crate::windows::{u16_at, u32_at};
use crate::{Error, Result};

/// Identifies objects and types.
pub(crate) type Guid = [u8; 16];

/// The first three parts are stored with the least significant byte first.
pub(crate) const fn guid(first: u32, second: u16, third: u16, rest: u64) -> Guid {
    let (a, b, c, d) = (
        first.to_le_bytes(),
        second.to_le_bytes(),
        third.to_le_bytes(),
        rest.to_be_bytes(),
    );
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6],
        d[7],
    ]
}

pub(crate) const HEADER: Guid = guid(0x75b22630, 0x668e, 0x11cf, 0xa6d9_00aa_0062_ce6c);
pub(crate) const DATA: Guid = guid(0x75b22636, 0x668e, 0x11cf, 0xa6d9_00aa_0062_ce6c);
pub(crate) const SIMPLE_INDEX: Guid = guid(0x33000890, 0xe5b1, 0x11cf, 0x89f4_00a0_c903_49cb);

const FILE_PROPERTIES: Guid = guid(0x8cabdca1, 0xa947, 0x11cf, 0x8ee4_00c0_0c20_5365);
const STREAM_PROPERTIES: Guid = guid(0xb7dc0791, 0xa9b7, 0x11cf, 0x8ee6_00c0_0c20_5365);
const HEADER_EXTENSION: Guid = guid(0x5fbf03b5, 0xa92e, 0x11cf, 0x8ee3_00c0_0c20_5365);
const EXTENDED_STREAM: Guid = guid(0x14e6a5cb, 0xc672, 0x4332, 0x8399_a969_5206_5b5a);
const LANGUAGES: Guid = guid(0x7c4346a9, 0xefe0, 0x4bfc, 0xb229_393e_de41_5c85);
const EXTENDED_CONTENT: Guid = guid(0xd2d0a440, 0xe307, 0x11d2, 0x97f0_00a0_c95e_a850);
const METADATA: Guid = guid(0xc5f8cbea, 0x5baf, 0x4877, 0x8467_aa8c_44fa_4cca);
const METADATA_LIBRARY: Guid = guid(0x44231c94, 0x9498, 0x49d1, 0xa141_1d13_4e45_7054);

/// What is there if the file is protected.
const ENCRYPTION: [Guid; 3] = [
    guid(0x2211b3fb, 0xbd23, 0x11d2, 0xb4b7_00a0_c955_fc6e),
    guid(0x298ae614, 0x2622, 0x4c17, 0xb935_dae0_7ee9_289c),
    guid(0x43058533, 0x6981, 0x49e6, 0x9b74_ad12_cb86_d58c),
];

const AUDIO: Guid = guid(0xf8699e40, 0x5b4d, 0x11cf, 0xa8fd_0080_5f5c_442b);
const VIDEO: Guid = guid(0xbc19efc0, 0x5b4d, 0x11cf, 0xa8fd_0080_5f5c_442b);
const JFIF: Guid = guid(0xb61be100, 0x5b4e, 0x11cf, 0xa8fd_0080_5f5c_442b);

const AUDIO_SPREAD: Guid = guid(0xbfc3cd50, 0x618f, 0x11cf, 0x8bb2_00aa_00b4_e220);

const SAMPLE_DURATION: Guid = guid(0xc6bd9450, 0x867f, 0x4907, 0x83a3_c779_21b7_33ad);
const BINARY: Guid = guid(0x3afb65e2, 0x47ef, 0x40f2, 0xac2c_70a9_0d71_d343);
pub(crate) const RECORDED: Guid = guid(0xfd3cc02a, 0x06db, 0x4cfa, 0x801c_7212_d387_45e4);
const PIXEL_ASPECT: Guid = guid(0x1b1ee554, 0xf9ea, 0x4bc8, 0x821a_376b_74e4_c4b8);

pub(crate) fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    let bytes = data.get(at..at.checked_add(8)?)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

/// An object starts with its type and size, which includes these.
pub(crate) const OBJECT: usize = 24;

/// Goes through objects that follow each other. The last one can be cut off.
fn objects(mut data: &[u8]) -> impl Iterator<Item = (Guid, &[u8])> {
    std::iter::from_fn(move || {
        let kind = *data.first_chunk()?;
        let size = usize::try_from(u64_at(data, 16)?).unwrap_or(usize::MAX);
        if size < OBJECT {
            return None;
        }
        let (object, rest) = data.split_at(size.min(data.len()));
        data = rest;
        Some((kind, &object[OBJECT..]))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Audio,
    Video,
    /// Single pictures in JPEG.
    Jpeg,
    /// Something else, whose format starts with a media type of Windows. Recordings
    /// of Windows Media Center (DVR-MS) have this for sound and subtitles.
    Binary,
    /// For example commands, which tell a player to show a text or a website.
    Other,
}

/// Sound can be mixed up, so that a lost packet does less harm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Spread {
    /// How many packets are mixed.
    pub span: usize,
    pub packet: usize,
    pub chunk: usize,
}

impl Spread {
    fn parse(data: &[u8]) -> Option<Spread> {
        let spread = Spread {
            span: usize::from(*data.first()?),
            packet: u16_at(data, 1)?.into(),
            chunk: u16_at(data, 3)?.into(),
        };
        let is_usable = spread.span > 1
            && spread.chunk > 0
            && spread.packet > spread.chunk
            && spread.packet % spread.chunk == 0;
        is_usable.then_some(spread)
    }

    /// Puts the chunks into their order. If there is not the right number of
    /// them, they stay as they are.
    pub fn restore(&self, data: Vec<u8>) -> Vec<u8> {
        if data.len() != self.span * self.packet {
            return data;
        }
        let rows = self.packet / self.chunk;
        let places = (0..rows).flat_map(|row| (0..self.span).map(move |at| at * rows + row));
        places
            .flat_map(|place| &data[place * self.chunk..][..self.chunk])
            .copied()
            .collect()
    }
}

/// Something that comes with each media object of a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Extension {
    /// How long it lasts, in milliseconds.
    Duration,
    PixelAspect,
    /// When it starts and ends, in recordings of Windows Media Center.
    Recorded,
    Other,
}

#[derive(Debug, Clone)]
pub(crate) struct Stream {
    pub number: u8,
    pub kind: Kind,
    /// `WAVEFORMATEX` or `BITMAPINFOHEADER`, with what comes after it.
    pub format: Vec<u8>,
    /// For JPEG, which has no `BITMAPINFOHEADER`.
    pub size: Option<(u32, u32)>,
    pub spread: Option<Spread>,
    pub is_encrypted: bool,
    pub language: Option<String>,
    pub name: Option<String>,
    /// With their sizes. If a size is `None`, it is in front of the contents.
    pub extensions: Vec<(Extension, Option<usize>)>,
    pub pixel_aspect: Option<(u32, u32)>,
    /// Whether the bit rate changes, so that sizes do not tell how long
    /// something lasts.
    pub has_variable_rate: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Headers {
    pub streams: Vec<Stream>,
    pub packet_size: u32,
    /// How much later all times are, in milliseconds.
    pub preroll: u64,
    /// In milliseconds, if the file knows it.
    pub duration: Option<u64>,
    /// Whether it was written while it was sent, so that sizes and times are not
    /// known.
    pub is_broadcast: bool,
    /// Whether it is a protected recording of Windows Media Center.
    pub is_protected: bool,
}

/// What an object says about a stream apart from its properties.
#[derive(Default)]
struct Details {
    stream: u8,
    language: Option<u16>,
    name: Option<String>,
    extensions: Vec<(Extension, Option<usize>)>,
}

/// A number that is given for a stream, or for all if that is 0.
struct Attribute {
    stream: u8,
    name: String,
    value: u32,
}

#[derive(Default)]
struct Parser {
    headers: Headers,
    data_size: u64,
    packet_count: u64,
    packet_sizes: (u32, u32),
    languages: Vec<Option<String>>,
    details: Vec<Details>,
    attributes: Vec<Attribute>,
    is_encrypted: bool,
}

/// Reads the contents of the header, without its own type, size and count.
/// `data_size` is the size of all data packets together.
pub(crate) fn parse(data: &[u8], data_size: u64) -> Result<Headers> {
    let mut parser = Parser {
        data_size,
        ..Parser::default()
    };
    for (kind, contents) in objects(data) {
        if kind == HEADER_EXTENSION {
            // It has another type, a number and its size first.
            for (kind, contents) in objects(contents.get(22..).unwrap_or(&[])) {
                // What is damaged is left out.
                let _ = parser.object(kind, contents);
            }
        } else {
            let _ = parser.object(kind, contents);
        }
    }
    parser.finish()
}

impl Parser {
    fn object(&mut self, kind: Guid, data: &[u8]) -> Option<()> {
        match kind {
            FILE_PROPERTIES => {
                self.packet_count = u64_at(data, 32)?;
                // It is in units of 100 nanoseconds.
                let duration = u64_at(data, 40)? / 10_000;
                self.headers.preroll = u64_at(data, 56)?;
                self.headers.is_broadcast = u32_at(data, 64)? & 1 != 0;
                self.packet_sizes = (u32_at(data, 68)?, u32_at(data, 72)?);
                let duration = duration.checked_sub(self.headers.preroll);
                self.headers.duration = duration
                    .filter(|&duration| duration > 0)
                    .filter(|_| !self.headers.is_broadcast);
            }
            STREAM_PROPERTIES => self.stream(data)?,
            EXTENDED_STREAM => self.extended_stream(data)?,
            LANGUAGES => {
                let mut rest = data.get(2..)?;
                for _ in 0..u16_at(data, 0)? {
                    let (&size, after) = rest.split_first()?;
                    let (name, after) = after.split_at_checked(size.into())?;
                    self.languages.push(language::code(&text(name)));
                    rest = after;
                }
            }
            METADATA | METADATA_LIBRARY => {
                let mut rest = data.get(2..)?;
                for _ in 0..u16_at(data, 0)? {
                    let stream = u16_at(rest, 2)?;
                    let name_size = usize::from(u16_at(rest, 4)?);
                    let kind = u16_at(rest, 6)?;
                    let size = u32_at(rest, 8)? as usize;
                    let (name, after) = rest.get(12..)?.split_at_checked(name_size)?;
                    let (value, after) = after.split_at_checked(size)?;
                    self.attribute(stream, name, kind, value);
                    rest = after;
                }
            }
            EXTENDED_CONTENT => {
                let mut rest = data.get(2..)?;
                for _ in 0..u16_at(data, 0)? {
                    let size = usize::from(u16_at(rest, 0)?);
                    let (name, after) = rest.get(2..)?.split_at_checked(size)?;
                    let size = usize::from(u16_at(after, 2)?);
                    let (value, next) = after.get(4..)?.split_at_checked(size)?;
                    self.attribute(0, name, u16_at(after, 0)?, value);
                    rest = next;
                }
            }
            _ if ENCRYPTION.contains(&kind) => self.is_encrypted = true,
            _ => {}
        }
        Some(())
    }

    /// Remembers a number.
    fn attribute(&mut self, stream: u16, name: &[u8], kind: u16, value: &[u8]) {
        // Truth values, and numbers of 32, 64 and 16 bits.
        let value = match kind {
            2..=5 => u32_at(value, 0).or(u16_at(value, 0).map(u32::from)),
            _ => None,
        };
        if let (Some(value), Ok(stream)) = (value, u8::try_from(stream)) {
            self.attributes.push(Attribute {
                stream,
                name: text(name),
                value,
            });
        }
    }

    fn stream(&mut self, data: &[u8]) -> Option<()> {
        let kind = match *data.first_chunk::<16>()? {
            AUDIO => Kind::Audio,
            VIDEO => Kind::Video,
            JFIF => Kind::Jpeg,
            BINARY => Kind::Binary,
            _ => Kind::Other,
        };
        let correction = data.get(16..32)?;
        let format_size = u32_at(data, 40)? as usize;
        let correction_size = u32_at(data, 44)? as usize;
        let flags = u16_at(data, 48)?;
        let number = (flags & 0x7f) as u8;
        if number == 0 || self.headers.streams.iter().any(|s| s.number == number) {
            return None;
        }
        let rest = data.get(54..)?;
        let (format, rest) = rest.split_at(format_size.min(rest.len()));
        let spread = rest.get(..correction_size.min(rest.len()));
        let spread = spread.filter(|_| correction == AUDIO_SPREAD);
        let mut size = None;
        let format = match kind {
            // The size of the window comes before the format.
            Kind::Video => {
                size = u32_at(format, 0).zip(u32_at(format, 4));
                let length = usize::from(u16_at(format, 9).unwrap_or(0));
                let format = format.get(11..).unwrap_or(&[]);
                &format[..length.min(format.len())]
            }
            Kind::Jpeg => {
                size = u32_at(format, 0).zip(u32_at(format, 4));
                &[]
            }
            Kind::Audio | Kind::Binary | Kind::Other => format,
        };
        self.headers.streams.push(Stream {
            number,
            kind,
            format: format.to_vec(),
            size,
            spread: spread.and_then(Spread::parse),
            is_encrypted: flags & 0x8000 != 0,
            language: None,
            name: None,
            extensions: Vec::new(),
            pixel_aspect: None,
            has_variable_rate: false,
        });
        Some(())
    }

    fn extended_stream(&mut self, data: &[u8]) -> Option<()> {
        let mut details = Details {
            stream: u8::try_from(u16_at(data, 48)?).ok()?,
            language: u16_at(data, 50),
            ..Details::default()
        };
        let mut rest = data.get(64..)?;
        for _ in 0..u16_at(data, 60)? {
            let size = usize::from(u16_at(rest, 2)?);
            let (name, after) = rest.get(4..)?.split_at_checked(size)?;
            let name = text(name);
            details.name = details.name.or(Some(name).filter(|name| !name.is_empty()));
            rest = after;
        }
        for _ in 0..u16_at(data, 62)? {
            let kind = match *rest.first_chunk::<16>()? {
                SAMPLE_DURATION => Extension::Duration,
                PIXEL_ASPECT => Extension::PixelAspect,
                RECORDED => Extension::Recorded,
                _ => Extension::Other,
            };
            let size = u16_at(rest, 16)?;
            let size = (size != u16::MAX).then_some(size.into());
            details.extensions.push((kind, size));
            let more = u32_at(rest, 18)? as usize;
            rest = rest.get(22..)?.get(more..)?;
        }
        self.details.push(details);
        // A stream that old players should not see has its properties here.
        for (kind, contents) in objects(rest) {
            if kind == STREAM_PROPERTIES {
                self.stream(contents)?;
            }
        }
        Some(())
    }

    fn finish(mut self) -> Result<Headers> {
        for details in self.details {
            let mut streams = self.headers.streams.iter_mut();
            let Some(stream) = streams.find(|stream| stream.number == details.stream) else {
                continue;
            };
            let language = details.language.map(usize::from);
            stream.language = language.and_then(|at| self.languages.get(at).cloned().flatten());
            stream.name = details.name;
            stream.extensions = details.extensions;
        }
        for stream in &mut self.headers.streams {
            let value = |name: &str| {
                let all = || self.attributes.iter().filter(|a| a.name == name);
                let own = all().find(|attribute| attribute.stream == stream.number);
                let found = own.or_else(|| all().find(|attribute| attribute.stream == 0));
                found.map(|attribute| attribute.value)
            };
            let aspect = value("AspectRatioX").zip(value("AspectRatioY"));
            stream.pixel_aspect = aspect.filter(|&(x, y)| x > 0 && y > 0);
            stream.has_variable_rate = value("IsVBR").is_some_and(|value| value != 0);
        }
        let mut attributes = self.attributes.iter();
        self.headers.is_protected =
            attributes.any(|a| a.name == "WM/WMRVContentProtected" && a.value != 0);
        let streams = &mut self.headers.streams;
        if self.is_encrypted && !streams.iter().any(|stream| stream.is_encrypted) {
            for stream in streams {
                stream.is_encrypted = matches!(stream.kind, Kind::Audio | Kind::Video);
            }
        }
        self.headers.packet_size = match self.packet_sizes {
            (smallest, largest) if smallest == largest => largest,
            // They should be the same.
            _ => {
                let size = self.data_size.checked_div(self.packet_count);
                let size = size.filter(|size| size * self.packet_count == self.data_size);
                let size = size.and_then(|size| u32::try_from(size).ok());
                size.ok_or(Error::Unsupported("ASF packets of different sizes"))?
            }
        };
        Ok(self.headers)
    }
}

/// Text in UTF-16, up to a zero.
pub(crate) fn text(data: &[u8]) -> String {
    let units = data.chunks_exact(2).map(|two| [two[0], two[1]]);
    let units = units.map(u16::from_le_bytes).take_while(|&unit| unit != 0);
    let text: String = char::decode_utf16(units)
        .map(|letter| letter.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    text.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_sound() {
        // Three packets of two chunks each.
        let spread = Spread::parse(&[3, 4, 0, 2, 0, 1, 0, 0]).unwrap();
        let data = b"AaDdBbEeCcFf".to_vec();
        assert_eq!(spread.restore(data), b"AaBbCcDdEeFf");
        assert_eq!(spread.restore(vec![1, 2, 3]), [1, 2, 3]);
        assert_eq!(Spread::parse(&[1, 4, 0, 2, 0, 1, 0, 0]), None);
        assert_eq!(Spread::parse(&[3, 4, 0, 3, 0, 1, 0, 0]), None);
    }
}
