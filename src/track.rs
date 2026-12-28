//! Tracks and what the file tells about them.

/// A video, audio, subtitle or other track.
#[derive(Debug, Clone)]
pub struct Track {
    pub(crate) id: u32,
    pub(crate) program: u16,
    pub(crate) stream_type: u8,
    pub(crate) codec: Codec,
    pub(crate) config: Option<Vec<u8>>,
    pub(crate) video: Option<VideoInfo>,
    pub(crate) audio: Option<AudioInfo>,
    pub(crate) language: Option<String>,
    pub(crate) is_for_hearing_impaired: bool,
    pub(crate) is_for_visual_impaired: bool,
    pub(crate) is_encrypted: bool,
    pub(crate) subtitle_pages: Vec<SubtitlePage>,
    pub(crate) descriptors: Vec<Descriptor>,
}

/// What a track contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TrackKind {
    /// Pictures.
    Video,
    /// Sound.
    Audio,
    /// Subtitles, as text or as pictures.
    Subtitle,
    /// Something else, such as menus or data for a receiver.
    Other,
}

/// How the contents of a track are coded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Codec {
    /// H.264. Packets are NAL units with start codes (Annex B), and the
    /// parameter sets are among them. The same goes for HEVC and VVC.
    H264,
    /// The pictures for the second eye of 3D video, as Blu-ray discs have them
    /// in a track of their own.
    H264Mvc,
    #[allow(missing_docs)]
    Hevc,
    #[allow(missing_docs)]
    Vvc,
    #[allow(missing_docs)]
    Av1,
    #[allow(missing_docs)]
    Mpeg1Video,
    /// MPEG-2. Some programs say this for MPEG-1 too, which decoders for MPEG-2
    /// can also read.
    Mpeg2Video,
    /// MPEG-4 Part 2.
    Mpeg4Video,
    /// VC-1, the Advanced Profile with start codes.
    Vc1,
    /// AAC. Each packet starts with an ADTS header.
    Aac,
    /// AAC in LATM, with a LOAS header at the start of each packet.
    AacLatm,
    /// MPEG-1 and MPEG-2 audio of all three layers.
    Mp3,
    #[allow(missing_docs)]
    Ac3,
    /// E-AC-3. Packets contain all substreams for the same time.
    Eac3,
    #[allow(missing_docs)]
    Ac4,
    /// DTS and DTS-HD. Packets contain the core together with its extensions.
    Dts,
    /// Dolby TrueHD. A packet is an access unit.
    TrueHd,
    /// Opus. The [configuration](Track::config) is as in Ogg and Matroska.
    Opus,
    /// Uncompressed audio. [`AudioInfo::pcm`] has the details. 20 bits are
    /// stored in 24.
    Pcm,
    /// Uncompressed audio of SMPTE ST 302, with its header.
    Smpte302,
    /// Subtitles of Blu-ray discs. A packet has all segments up to the end of a
    /// display set, as in Matroska.
    Pgs,
    /// Text subtitles of Blu-ray discs (TextST).
    TextSt,
    /// DVB subtitles (ETSI EN 300 743), as they are in the PES packets.
    /// [`Track::subtitle_pages`] tells which pages there are.
    DvbSubtitle,
    /// Teletext (ETSI EN 300 472), as it is in the PES packets.
    /// [`Track::subtitle_pages`] tells which pages there are.
    Teletext,
    /// Subtitles of DVDs, as in Matroska (VobSub). A packet is a whole subtitle.
    /// Its colors and the language are in the `.IFO` files next to the video.
    DvdSubtitle,
    /// Subtitles of Super Video CDs (OGT). A packet is a whole subtitle, from its
    /// size on. The headers of its parts are left out.
    SvcdSubtitle,
    /// Subtitles of China Video Discs (CVD). A packet is a whole subtitle, from
    /// its size on.
    CvdSubtitle,
    /// Everything else. [`Track::stream_type`] and [`Track::descriptors`] tell
    /// more.
    Other,
}

impl Codec {
    pub(crate) fn kind(self) -> TrackKind {
        use Codec::*;
        match self {
            H264 | H264Mvc | Hevc | Vvc | Av1 | Mpeg1Video | Mpeg2Video | Mpeg4Video | Vc1 => {
                TrackKind::Video
            }
            Aac | AacLatm | Mp3 | Ac3 | Eac3 | Ac4 | Dts | TrueHd | Opus | Pcm | Smpte302 => {
                TrackKind::Audio
            }
            Pgs | TextSt | DvbSubtitle | Teletext | DvdSubtitle | SvcdSubtitle | CvdSubtitle => {
                TrackKind::Subtitle
            }
            Other => TrackKind::Other,
        }
    }
}

/// What the first picture says about the video. It can change later.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct VideoInfo {
    /// Width in pixels, after cropping.
    pub width: u32,
    /// Height in pixels, after cropping.
    pub height: u32,
    /// Width and height of a pixel in relation to each other, if known. (1, 1)
    /// is square.
    pub pixel_aspect: Option<(u32, u32)>,
}

/// What the first frame says about the sound. It can change later.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AudioInfo {
    /// Number of channels, or 0 if it is not known without decoding. Channels in
    /// extensions of E-AC-3 and DTS are not counted.
    pub channels: u32,
    /// Sample rate in Hz, or 0 if it is not known without decoding. For HE-AAC,
    /// this can be half of what the decoder returns.
    pub sample_rate: u32,
    /// For uncompressed audio.
    pub pcm: Option<PcmFormat>,
}

/// How uncompressed audio is stored. The channels are interleaved, in the order
/// of WAVE files: front left, front right, center, LFE, then the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcmFormat {
    /// Bits per sample of one channel.
    pub bits: u32,
    /// Floating point instead of integers.
    pub is_float: bool,
    /// Whether integers are signed. Otherwise the middle of the range is
    /// silence.
    pub is_signed: bool,
    /// Whether the most significant byte comes first.
    pub is_big_endian: bool,
}

/// Subtitles that are together with others in a track, for teletext and DVB
/// subtitles.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SubtitlePage {
    /// The language as an ISO 639-2 code, such as `por`.
    pub language: Option<String>,
    /// What the page is for.
    pub kind: SubtitlePageKind,
    /// The number of a teletext page as people know it, such as 888, or the
    /// composition page of DVB subtitles.
    pub number: u16,
    /// The ancillary page of DVB subtitles.
    pub ancillary: Option<u16>,
}

/// What a [`SubtitlePage`] is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SubtitlePageKind {
    /// Subtitles.
    Normal,
    /// Subtitles for users with hearing impairments.
    HearingImpaired,
    /// Other pages of teletext, such as news.
    Other,
}

/// Something else that the file says about a track, as it is in the file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Descriptor {
    /// What it is, for example 5 for a registration.
    pub tag: u8,
    #[allow(missing_docs)]
    pub data: Vec<u8>,
}

impl Track {
    /// The number of the track in the file. For MPEG-TS this is the PID. Two
    /// tracks have the same one if they are mixed, as TrueHD and AC-3 are on
    /// Blu-ray discs.
    ///
    /// For program streams it is the stream ID, such as `0xe0` for video. If
    /// several tracks share that, the number of the track follows it, such as
    /// `0xbd80` for the first AC-3 track of a DVD and `0xbd20` for its first
    /// subtitles.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// The number of its [program](crate::Program).
    pub fn program(&self) -> u16 {
        self.program
    }

    /// What it contains.
    pub fn kind(&self) -> TrackKind {
        self.codec.kind()
    }

    /// How the contents are coded.
    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// The number that stands for the codec in the program map of MPEG-TS, or 0
    /// if the file has none.
    pub fn stream_type(&self) -> u8 {
        self.stream_type
    }

    /// What the decoder needs before the first packet. Most codecs have it in
    /// the packets instead, and this is `None`.
    pub fn config(&self) -> Option<&[u8]> {
        self.config.as_deref()
    }

    /// Details of a video track, if they were found at the start of the file.
    pub fn video(&self) -> Option<&VideoInfo> {
        self.video.as_ref()
    }

    /// Details of an audio track, if they were found at the start of the file.
    pub fn audio(&self) -> Option<&AudioInfo> {
        self.audio.as_ref()
    }

    /// The language as an ISO 639-2 code, such as `por`.
    pub fn language(&self) -> Option<&str> {
        self.language.as_deref()
    }

    /// Whether the track is for users with hearing impairments.
    pub fn is_for_hearing_impaired(&self) -> bool {
        self.is_for_hearing_impaired
    }

    /// Whether the track is for users with visual impairments, for example
    /// because it describes the pictures.
    pub fn is_for_visual_impaired(&self) -> bool {
        self.is_for_visual_impaired
    }

    /// Whether the track is encrypted at the start of the file. Encrypted parts
    /// are left out.
    pub fn is_encrypted(&self) -> bool {
        self.is_encrypted
    }

    /// The subtitles in a track of teletext or DVB subtitles.
    pub fn subtitle_pages(&self) -> &[SubtitlePage] {
        &self.subtitle_pages
    }

    /// Everything that the program map says about the track.
    pub fn descriptors(&self) -> &[Descriptor] {
        &self.descriptors
    }
}
