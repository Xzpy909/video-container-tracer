use std::io::{Read, Seek};

use crate::source::Source;
use crate::ts::layout::Layout;
use crate::{Result, Track, ps, raw, ts};

/// The formats that this crate reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Format {
    /// An MPEG transport stream, with packets of 188 bytes, or with bytes for
    /// error correction after each.
    MpegTs,
    /// An MPEG transport stream with a time before each packet, as on Blu-ray
    /// discs and from AVCHD cameras.
    M2ts,
    /// An MPEG program stream, as on DVDs and from DVD recorders.
    MpegPs,
    /// An MPEG program stream in the sectors of a Video CD or Super Video CD.
    VideoCd,
    /// MPEG-1 or MPEG-2 video without a container.
    MpegVideo,
}

impl Format {
    /// Tells the format of a file from its start. Give at least 2 KB of it, or
    /// all of a smaller file, and more if there may be something else before the
    /// contents.
    pub fn detect(start: &[u8]) -> Option<Format> {
        let layout = Layout::detect(start);
        let format = layout.map(|layout| layout.format());
        let format = format.or_else(|| ps::detect(start));
        format.or_else(|| raw::detect(start).then_some(Format::MpegVideo))
    }
}

/// An open file.
///
/// Reads are buffered, so there is no need for a
/// [`BufReader`](std::io::BufReader).
pub struct Reader<R> {
    format: Format,
    demuxer: Demuxer<R>,
}

/// What reads each format.
enum Demuxer<R> {
    Ts(Box<ts::Demuxer<R>>),
    Ps(Box<ps::Demuxer<R>>),
    Raw(Box<raw::Demuxer<R>>),
}

/// Calls a method of any of them.
macro_rules! with {
    ($demuxer:expr, $inner:ident => $call:expr) => {
        match $demuxer {
            Demuxer::Ts($inner) => $call,
            Demuxer::Ps($inner) => $call,
            Demuxer::Raw($inner) => $call,
        }
    };
}

/// A picture, a frame of sound, a subtitle or something else.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Packet {
    /// Index of its track in [`Reader::tracks`].
    pub track: usize,
    /// When to show or play it, from the start of the file. This is `None` if
    /// the file does not tell. Video then goes on at the usual pace.
    pub time: Option<i64>,
    /// When to decode it, if that is different from `time`.
    pub decode_time: Option<i64>,
    /// How long it lasts. This is only known for sound.
    pub duration: Option<i64>,
    /// How much of the start of the decoded sound to throw away.
    pub trim_start: i64,
    /// How much of the end of the decoded sound to throw away.
    pub trim_end: i64,
    /// Whether decoding can start here.
    pub is_key: bool,
    /// Whether a part of it is missing.
    pub is_damaged: bool,
    /// Where it starts in the file. More precisely, this is the place of the
    /// packet of the container that its first byte came with.
    pub offset: u64,
    /// What to give to the decoder. [`Codec`](crate::Codec) tells what that is.
    pub data: Vec<u8>,
}

/// A television channel or something similar. Most files have only one.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Program {
    /// The number that [`Track::program`] refers to.
    pub number: u16,
    /// Its name, if the file tells.
    pub name: Option<String>,
    /// Who provides it, if the file tells.
    pub provider: Option<String>,
    /// The time in the file that counts as 0, in units of 1/90000 seconds.
    pub start_time: Option<u64>,
}

impl<R: Read + Seek> Reader<R> {
    /// Opens a file and finds its tracks. For that it reads up to 8 MB at the
    /// start, and up to as much at the end to find out how long it is. In a
    /// program stream, it also looks at places in between, because the times can
    /// start again there.
    pub fn open(reader: R) -> Result<Reader<R>> {
        // Where the first packet of each format can be.
        const START: usize = 128 << 10;
        let mut source = Source::new(reader)?;
        let mut start = vec![0; START];
        let count = source.read_at(0, &mut start)?;
        let demuxer = match Format::detect(&start[..count]) {
            Some(format @ (Format::MpegPs | Format::VideoCd)) => {
                Demuxer::Ps(Box::new(ps::Demuxer::open(source, format)?))
            }
            Some(Format::MpegVideo) => Demuxer::Raw(Box::new(raw::Demuxer::open(source)?)),
            // This also tells why it cannot be read.
            Some(Format::MpegTs | Format::M2ts) | None => {
                Demuxer::Ts(Box::new(ts::Demuxer::open(source)?))
            }
        };
        Ok(Reader {
            format: with!(&demuxer, demuxer => demuxer.format()),
            demuxer,
        })
    }

    /// The format of the file.
    pub fn format(&self) -> Format {
        self.format
    }

    /// All tracks. Other methods take an index in this list.
    ///
    /// In recordings of broadcasts and on DVDs, tracks can appear in the middle. They are
    /// added to the end when [`Reader::next_packet`] gets there.
    pub fn tracks(&self) -> &[Track] {
        with!(&self.demuxer, demuxer => demuxer.tracks())
    }

    /// The programs that the tracks belong to.
    pub fn programs(&self) -> &[Program] {
        with!(&self.demuxer, demuxer => demuxer.programs())
    }

    /// How long the file plays, if that could be found out. This is an estimate
    /// for large files with video without a container.
    pub fn duration(&self) -> Option<i64> {
        with!(&self.demuxer, demuxer => demuxer.duration())
    }

    /// Chooses the tracks for [`Reader::next_packet`] from here on. Without
    /// this, it goes through all of them, also those that appear later.
    ///
    /// Choosing a track in the middle of the file may not start with a key
    /// packet, unless there is a [`Reader::seek`] afterwards.
    pub fn select(&mut self, tracks: &[usize]) {
        with!(&mut self.demuxer, demuxer => demuxer.select(tracks))
    }

    /// Reads the next packet of the selected tracks, or `None` at the end. Each
    /// track is in decoding order.
    ///
    /// Damaged parts are skipped, and packets that lack something because of it
    /// are [marked](Packet::is_damaged). So the only error is [`Error::Io`](crate::Error::Io).
    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        with!(&mut self.demuxer, demuxer => demuxer.next_packet())
    }

    /// Goes to the last place at or before a time where decoding can start. This
    /// is for the first selected video track, or if there is none, for the first
    /// audio track. If there is no such place, it is the first one in the file.
    ///
    /// The other tracks go on around the same place: video tracks at their next
    /// key packet, others at their next one. So some packets are earlier than
    /// the time, and have to be decoded but not shown.
    ///
    /// Reset the decoders after this. If it fails, seek again before reading on.
    pub fn seek(&mut self, time: i64) -> Result<()> {
        with!(&mut self.demuxer, demuxer => demuxer.seek(time))
    }
}

impl<R> std::fmt::Debug for Reader<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("Reader");
        debug.field("format", &self.format).finish_non_exhaustive()
    }
}
