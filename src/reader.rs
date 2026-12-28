use std::io::{Read, Seek};

use crate::source::Source;
use crate::ts::layout::Layout;
use crate::{
    Result, Track, animation, asf, avi, dv, flow, flv, media_center, mxf, nut, ogg, ps, pva, raw,
    rm, server, tivo, ts, y4m,
};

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
    /// AVI, also with the extensions of OpenDML and DivX.
    Avi,
    /// FLV of Flash, also with the codecs of Enhanced RTMP. F4V is not this but
    /// MP4.
    Flv,
    /// ASF, also known as WMV and WMA.
    Asf,
    /// RealMedia, and files with RealAudio only.
    RealMedia,
    /// Ogg, also in its older variant OGM.
    Ogg,
    /// DV of camcorders without a container, with its sound.
    Dv,
    /// GXF of Grass Valley's servers for television stations.
    Gxf,
    /// LXF of the servers of Leitch and Harris.
    Lxf,
    /// MXF, from professional cameras, broadcasters, editing programs and digital
    /// cinema.
    Mxf,
    /// WTV, the recordings of Windows Media Center since 2008.
    Wtv,
    /// DVR-MS, the recordings of Windows Media Center before that.
    DvrMs,
    /// PVA of TechnoTrend's cards for digital television.
    Pva,
    /// Recordings of TiVo. Those that were copied to a computer (`.TiVo`) are encrypted,
    /// so their tracks have no packets.
    Tivo,
    /// NUT of FFmpeg and MPlayer.
    Nut,
    /// Y4M (YUV4MPEG2), uncompressed pictures for passing them from program to program.
    Y4m,
    /// Bink of RAD Game Tools, versions 1.x. Bink 2 (`.bk2`) is another format.
    Bink,
    /// Smacker of RAD Game Tools, from before Bink.
    Smacker,
    /// FLI and FLC of Autodesk Animator, also as in some games.
    Flic,
    /// ANIM of the Amiga, also with sound.
    Anim,
    /// PSMF, the videos of Sony's PSP (`.pmf`).
    Psmf,
    /// USM of CRI, the videos in many games.
    Usm,
    /// NSV of Nullsoft, for television on the web.
    Nsv,
    /// VIVO, an early format for video on the web (`.viv`).
    Vivo,
}

impl Format {
    /// Tells the format of a file from its start. Give at least 2 KB of it, or
    /// all of a smaller file, and more if there may be something else before the
    /// contents. [`Format::DvrMs`] can look like [`Format::Asf`] with less than
    /// 128 KB.
    pub fn detect(start: &[u8]) -> Option<Format> {
        if avi::detect(start) {
            return Some(Format::Avi);
        }
        if flv::detect(start) {
            return Some(Format::Flv);
        }
        // DVR-MS is a kind of ASF.
        if let Some(format) = media_center::detect(start) {
            return Some(format);
        }
        if asf::detect(start) {
            return Some(Format::Asf);
        }
        if rm::detect(start) {
            return Some(Format::RealMedia);
        }
        if ogg::detect(start) {
            return Some(Format::Ogg);
        }
        if let Some(format) = server::detect(start) {
            return Some(format);
        }
        if dv::detect(start) {
            return Some(Format::Dv);
        }
        if mxf::detect(start) {
            return Some(Format::Mxf);
        }
        if pva::detect(start) {
            return Some(Format::Pva);
        }
        if tivo::detect(start) {
            return Some(Format::Tivo);
        }
        if nut::detect(start) {
            return Some(Format::Nut);
        }
        if y4m::detect(start) {
            return Some(Format::Y4m);
        }
        if let Some(format) = animation::detect(start) {
            return Some(format);
        }
        if let Some(format) = flow::detect(start) {
            return Some(format);
        }
        let layout = Layout::detect(start);
        let format = layout.map(|layout| layout.format());
        let format = format.or_else(|| ps::detect(start));
        let format = format.or_else(|| raw::detect(start).then_some(Format::MpegVideo));
        let format = format.or_else(|| dv::detect_later(start).then_some(Format::Dv));
        format.or_else(|| flow::detect_later(start))
    }
}

/// An open file.
///
/// Reads are buffered, so there is no need for a
/// [`BufReader`](std::io::BufReader).
pub struct Reader<R> {
    format: Format,
    demuxer: Demuxer<R>,
    /// Whether everything is encrypted, so that there are no packets.
    is_protected: bool,
}

/// What reads each format.
enum Demuxer<R> {
    Ts(Box<ts::Demuxer<R>>),
    Ps(Box<ps::Demuxer<ps::Packs<R>>>),
    Raw(Box<raw::Demuxer<R>>),
    Avi(Box<avi::Demuxer<R>>),
    Flv(Box<flv::Demuxer<R>>),
    Asf(Box<asf::Demuxer<R>>),
    Rm(Box<rm::Demuxer<R>>),
    Ogg(Box<ogg::Demuxer<R>>),
    Dv(Box<dv::Demuxer<R>>),
    Server(Box<server::Demuxer<R>>),
    Mxf(Box<mxf::Demuxer<R>>),
    MediaCenter(Box<media_center::Demuxer<R>>),
    Pva(Box<ps::Demuxer<pva::Packets<R>>>),
    Tivo(Box<ps::Demuxer<tivo::Records<R>>>),
    Nut(Box<nut::Demuxer<R>>),
    Y4m(Box<y4m::Demuxer<R>>),
    Animation(Box<animation::Demuxer<R>>),
    Usm(Box<flow::Demuxer<flow::Usm<R>, flow::UsmState>>),
    Nsv(Box<flow::Demuxer<flow::Nsv<R>, flow::NsvState>>),
    Vivo(Box<flow::Demuxer<flow::Vivo<R>, flow::VivoState>>),
}

/// Calls a method of the demuxer.
macro_rules! demuxer {
    ($reader:expr, $demuxer:ident => $call:expr) => {
        match &mut $reader.demuxer {
            Demuxer::Ts($demuxer) => $call,
            Demuxer::Ps($demuxer) => $call,
            Demuxer::Raw($demuxer) => $call,
            Demuxer::Avi($demuxer) => $call,
            Demuxer::Flv($demuxer) => $call,
            Demuxer::Asf($demuxer) => $call,
            Demuxer::Rm($demuxer) => $call,
            Demuxer::Ogg($demuxer) => $call,
            Demuxer::Dv($demuxer) => $call,
            Demuxer::Server($demuxer) => $call,
            Demuxer::Mxf($demuxer) => $call,
            Demuxer::MediaCenter($demuxer) => $call,
            Demuxer::Pva($demuxer) => $call,
            Demuxer::Tivo($demuxer) => $call,
            Demuxer::Nut($demuxer) => $call,
            Demuxer::Y4m($demuxer) => $call,
            Demuxer::Animation($demuxer) => $call,
            Demuxer::Usm($demuxer) => $call,
            Demuxer::Nsv($demuxer) => $call,
            Demuxer::Vivo($demuxer) => $call,
        }
    };
    (ref $reader:expr, $demuxer:ident => $call:expr) => {
        match &$reader.demuxer {
            Demuxer::Ts($demuxer) => $call,
            Demuxer::Ps($demuxer) => $call,
            Demuxer::Raw($demuxer) => $call,
            Demuxer::Avi($demuxer) => $call,
            Demuxer::Flv($demuxer) => $call,
            Demuxer::Asf($demuxer) => $call,
            Demuxer::Rm($demuxer) => $call,
            Demuxer::Ogg($demuxer) => $call,
            Demuxer::Dv($demuxer) => $call,
            Demuxer::Server($demuxer) => $call,
            Demuxer::Mxf($demuxer) => $call,
            Demuxer::MediaCenter($demuxer) => $call,
            Demuxer::Pva($demuxer) => $call,
            Demuxer::Tivo($demuxer) => $call,
            Demuxer::Nut($demuxer) => $call,
            Demuxer::Y4m($demuxer) => $call,
            Demuxer::Animation($demuxer) => $call,
            Demuxer::Usm($demuxer) => $call,
            Demuxer::Nsv($demuxer) => $call,
            Demuxer::Vivo($demuxer) => $call,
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
    ///
    /// AVI does not tell it for H.264, HEVC and VC-1, unless pictures are in the
    /// order in which they are shown. Only key packets have it then, and
    /// `decode_time` is there for the others. The same goes for H.264 and HEVC in
    /// ASF, unless the file has the times when they are shown.
    ///
    /// In MXF, H.264 without an index has this only for key packets. What comes before
    /// the start of the program has a time before 0. If there is a picture for each
    /// eye, both have the same time.
    ///
    /// In USM, H.264 is as in AVI. In PMF it can be missing for some pictures too.
    ///
    /// The first packets of Opus in Ogg can have a time before 0, because all of
    /// what is decoded from there is thrown away.
    pub time: Option<i64>,
    /// When to decode it, if that is different from `time`. RealMedia, WTV, DVR-MS and
    /// NUT do not tell it.
    pub decode_time: Option<i64>,
    /// How long it lasts. This is known for most sound, for subtitles in AVI, OGM,
    /// USM, NSV and Ogg, for captions in WTV and DVR-MS, for video in AVI, Ogg, DV, Bink, Smacker,
    /// FLIC, ANIM and Y4M, and for some video in ASF. In NUT, it is only known for
    /// uncompressed sound.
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
    ///
    /// For AVI it reads the index. If that is missing or damaged, it goes through
    /// the whole file, which can take a while. The same goes for NUT if it was written
    /// without syncpoints, and for Y4M whose pictures are not at equal distances,
    /// for NSV and VIVO that do not tell how long they are, and for USM with subtitles.
    pub fn open(reader: R) -> Result<Reader<R>> {
        // Where the first packet of each format can be.
        const START: usize = 128 << 10;
        let mut source = Source::new(reader)?;
        let mut start = vec![0; START];
        let count = source.read_at(0, &mut start)?;
        let format = Format::detect(&start[..count]);
        let (format, demuxer) = match format {
            Some(format @ Format::Avi) => {
                (format, Demuxer::Avi(Box::new(avi::Demuxer::open(source)?)))
            }
            Some(format @ Format::Flv) => {
                (format, Demuxer::Flv(Box::new(flv::Demuxer::open(source)?)))
            }
            Some(format @ Format::Asf) => {
                (format, Demuxer::Asf(Box::new(asf::Demuxer::open(source)?)))
            }
            Some(format @ Format::RealMedia) => {
                (format, Demuxer::Rm(Box::new(rm::Demuxer::open(source)?)))
            }
            Some(format @ Format::Ogg) => {
                (format, Demuxer::Ogg(Box::new(ogg::Demuxer::open(source)?)))
            }
            Some(format @ Format::Dv) => {
                (format, Demuxer::Dv(Box::new(dv::Demuxer::open(source)?)))
            }
            Some(format @ (Format::Gxf | Format::Lxf)) => {
                let demuxer = server::Demuxer::open(source, format)?;
                (format, Demuxer::Server(Box::new(demuxer)))
            }
            Some(format @ Format::Mxf) => {
                (format, Demuxer::Mxf(Box::new(mxf::Demuxer::open(source)?)))
            }
            Some(format @ (Format::Wtv | Format::DvrMs)) => {
                let demuxer = media_center::Demuxer::open(source, format)?;
                (format, Demuxer::MediaCenter(Box::new(demuxer)))
            }
            Some(format @ (Format::MpegPs | Format::VideoCd | Format::Psmf)) => {
                let demuxer = ps::Demuxer::open(ps::Packs::open(source, format)?)?;
                (format, Demuxer::Ps(Box::new(demuxer)))
            }
            Some(format @ Format::Pva) => {
                let demuxer = ps::Demuxer::open(pva::Packets::new(source))?;
                (format, Demuxer::Pva(Box::new(demuxer)))
            }
            Some(format @ Format::Tivo) => match tivo::protected_part(&start[..count]) {
                Some(part) => return Reader::open_protected(source, part, format),
                None => {
                    let demuxer = ps::Demuxer::open(tivo::Records::open(source)?)?;
                    (format, Demuxer::Tivo(Box::new(demuxer)))
                }
            },
            Some(format @ Format::Usm) => {
                let demuxer = flow::Demuxer::open(flow::Usm::open(source)?)?;
                (format, Demuxer::Usm(Box::new(demuxer)))
            }
            Some(format @ Format::Nsv) => {
                let demuxer = flow::Demuxer::open(flow::Nsv::open(source)?)?;
                (format, Demuxer::Nsv(Box::new(demuxer)))
            }
            Some(format @ Format::Vivo) => {
                let demuxer = flow::Demuxer::open(flow::Vivo::open(source)?)?;
                (format, Demuxer::Vivo(Box::new(demuxer)))
            }
            Some(format @ Format::Nut) => {
                (format, Demuxer::Nut(Box::new(nut::Demuxer::open(source)?)))
            }
            Some(format @ Format::Y4m) => {
                (format, Demuxer::Y4m(Box::new(y4m::Demuxer::open(source)?)))
            }
            Some(format @ (Format::Bink | Format::Smacker | Format::Flic | Format::Anim)) => {
                let demuxer = animation::Demuxer::open(source, format)?;
                (format, Demuxer::Animation(Box::new(demuxer)))
            }
            Some(format @ Format::MpegVideo) => {
                (format, Demuxer::Raw(Box::new(raw::Demuxer::open(source)?)))
            }
            // This also tells why it cannot be read.
            Some(Format::MpegTs | Format::M2ts) | None => {
                let demuxer = ts::Demuxer::open(source)?;
                (demuxer.format(), Demuxer::Ts(Box::new(demuxer)))
            }
        };
        Ok(Reader {
            format,
            demuxer,
            is_protected: false,
        })
    }

    /// Opens an encrypted file that has a stream of the MPEG family in it, to tell what
    /// the tracks are.
    fn open_protected(
        mut source: Source<R>,
        part: tivo::Protected,
        format: Format,
    ) -> Result<Reader<R>> {
        source.skip(part.start);
        let demuxer = match part.is_transport_stream {
            true => {
                let mut demuxer = ts::Demuxer::open(source)?;
                demuxer.mark_encrypted();
                Demuxer::Ts(Box::new(demuxer))
            }
            false => {
                let packs = ps::Packs::open(source, Format::MpegPs)?;
                let mut demuxer = ps::Demuxer::open(packs)?;
                demuxer.mark_encrypted();
                Demuxer::Ps(Box::new(demuxer))
            }
        };
        Ok(Reader {
            format,
            demuxer,
            is_protected: true,
        })
    }

    /// The format of the file.
    pub fn format(&self) -> Format {
        self.format
    }

    /// All tracks. Other methods take an index in this list.
    ///
    /// In recordings of broadcasts, on DVDs, in FLV, RealMedia, joined Ogg files
    /// and DV, tracks can appear in the middle. They are added to the end when
    /// [`Reader::next_packet`] gets there.
    pub fn tracks(&self) -> &[Track] {
        demuxer!(ref self, demuxer => demuxer.tracks())
    }

    /// The programs that the tracks belong to. Only files of the MPEG family have any.
    pub fn programs(&self) -> &[Program] {
        match &self.demuxer {
            Demuxer::Ts(demuxer) => demuxer.programs(),
            Demuxer::Ps(demuxer) => demuxer.programs(),
            Demuxer::Pva(demuxer) => demuxer.programs(),
            Demuxer::Tivo(demuxer) => demuxer.programs(),
            Demuxer::Raw(demuxer) => demuxer.programs(),
            Demuxer::Avi(_)
            | Demuxer::Flv(_)
            | Demuxer::Asf(_)
            | Demuxer::Rm(_)
            | Demuxer::Ogg(_)
            | Demuxer::Dv(_)
            | Demuxer::Server(_)
            | Demuxer::Mxf(_)
            | Demuxer::MediaCenter(_)
            | Demuxer::Nut(_)
            | Demuxer::Y4m(_)
            | Demuxer::Animation(_)
            | Demuxer::Usm(_)
            | Demuxer::Nsv(_)
            | Demuxer::Vivo(_) => &[],
        }
    }

    /// How long the file plays, if that could be found out. This is an estimate
    /// for large files with video without a container.
    pub fn duration(&self) -> Option<i64> {
        demuxer!(ref self, demuxer => demuxer.duration())
    }

    /// Chooses the tracks for [`Reader::next_packet`] from here on. Without
    /// this, it goes through all of them, also those that appear later.
    ///
    /// Choosing a track in the middle of the file may not start with a key
    /// packet, unless there is a [`Reader::seek`] afterwards.
    pub fn select(&mut self, tracks: &[usize]) {
        demuxer!(self, demuxer => demuxer.select(tracks));
    }

    /// Reads the next packet of the selected tracks, or `None` at the end. Each
    /// track is in decoding order.
    ///
    /// Damaged parts are skipped, and packets that lack something because of it
    /// are [marked](Packet::is_damaged). So the only error is [`Error::Io`](crate::Error::Io).
    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        if self.is_protected {
            return Ok(None);
        }
        demuxer!(self, demuxer => demuxer.next_packet())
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
        if self.is_protected {
            return Ok(());
        }
        demuxer!(self, demuxer => demuxer.seek(time))
    }
}

impl<R> std::fmt::Debug for Reader<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("Reader");
        debug.field("format", &self.format).finish_non_exhaustive()
    }
}
