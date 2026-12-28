//! Tracks and what the file tells about them.

/// A video, audio, subtitle or other track.
#[derive(Debug, Clone, Default)]
pub struct Track {
    pub(crate) id: u32,
    pub(crate) program: u16,
    pub(crate) stream_type: u8,
    pub(crate) codec: Codec,
    /// For [`Codec::Other`], if the file tells.
    pub(crate) other_kind: Option<TrackKind>,
    pub(crate) fourcc: Option<[u8; 4]>,
    pub(crate) format_tag: Option<u16>,
    pub(crate) windows_format: Option<Vec<u8>>,
    pub(crate) name: Option<String>,
    pub(crate) mime_type: Option<String>,
    pub(crate) label: Option<[u8; 16]>,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum Codec {
    /// H.264. Packets are NAL units with start codes (Annex B), and the
    /// parameter sets are among them, or for FLV and some AVI and ASF files in the
    /// [configuration](Track::config). The same goes for HEVC and VVC.
    ///
    /// AVC-Intra in MXF often has no parameter sets, or only in the first picture. They
    /// are in the configuration then too.
    H264,
    /// The pictures for the second eye of 3D video, as Blu-ray discs have them
    /// in a track of their own.
    H264Mvc,
    #[allow(missing_docs)]
    Hevc,
    #[allow(missing_docs)]
    Vvc,
    /// AV1. In FLV, packets are as in MP4, and the
    /// [configuration](Track::config) too.
    Av1,
    #[allow(missing_docs)]
    Mpeg1Video,
    /// MPEG-2. Some programs say this for MPEG-1 too, which decoders for MPEG-2
    /// can also read.
    Mpeg2Video,
    /// MPEG-4 Part 2.
    Mpeg4Video,
    /// VC-1, the Advanced Profile with start codes. In AVI and ASF, these can be
    /// missing at the start of a packet, and the sequence header is in the
    /// [configuration](Track::config), after a byte that does not belong to it.
    Vc1,
    /// Microsoft's first version of MPEG-4, which is not the same as Part 2.
    MsMpeg4V1,
    #[allow(missing_docs)]
    MsMpeg4V2,
    /// Also known as DivX 3.
    MsMpeg4V3,
    /// Windows Media Video 7.
    Wmv1,
    /// Windows Media Video 8.
    Wmv2,
    /// Windows Media Video 9, which is VC-1 in the Simple or Main Profile. The
    /// sequence header is the [configuration](Track::config).
    Wmv3,
    #[allow(missing_docs)]
    H263,
    /// RealVideo 5, also known as RealVideo 1.0.
    ///
    /// Packets of all versions of RealVideo are as in Matroska and FFmpeg: the number
    /// of slices minus 1 in a byte, then for each a 1 and where it starts after all
    /// of these, both in 32 bits with the lowest byte first, and then the slices. The
    /// [configuration](Track::config) is what follows the frame rate in the header.
    Rv10,
    /// RealVideo G2, also with the changes of RealVideo 8 (`RVTR`).
    Rv20,
    /// RealVideo 8.
    Rv30,
    /// RealVideo 9 and 10.
    Rv40,
    #[allow(missing_docs)]
    Vp8,
    #[allow(missing_docs)]
    Vp9,
    /// The version of H.263 in files of Vivo 2. That of Vivo 1 is [`Codec::H263`].
    VivoVideo,
    /// Sorenson's version of H.263 in FLV (Sorenson Spark).
    SorensonH263,
    /// On2 VP3, from which Theora was made. Like VP5, it is in NSV.
    Vp3,
    #[allow(missing_docs)]
    Vp5,
    /// On2 VP6. In NSV there is no configuration, and the picture is upside down compared
    /// to FLV. FFmpeg has two names for this, `vp6` and `vp6f`. In FLV, the
    /// [configuration](Track::config) is a byte that tells how many pixels to cut off: at
    /// the right side in the upper 4 bits, and at the bottom in the others.
    Vp6,
    /// VP6 with transparency. The same as VP6, but packets start with the size of
    /// the picture in 24 bits. A second one for the transparency follows it.
    Vp6Alpha,
    /// Screen Video of Flash.
    ScreenVideo,
    /// The second version of Screen Video.
    ScreenVideo2,
    /// Motion JPEG. The Huffman tables can be missing, and are the usual ones
    /// then.
    Mjpeg,
    /// Theora. The [configuration](Track::config) is as in Matroska: the number of
    /// headers minus 1, the sizes of all but the last one, each as bytes of 255 and
    /// a smaller one that are added up, and then the headers. The same goes for
    /// Vorbis and Kate.
    Theora,
    /// Dirac, also known as VC-2. The [configuration](Track::config) is the first
    /// sequence header.
    Dirac,
    /// DV. The packets can contain sound too. In files without a container and in
    /// some AVI files, this is also in tracks of its own.
    Dv,
    /// JPEG 2000. A packet is a picture, or in some MXF files one of its two fields.
    Jpeg2000,
    /// DNxHD and DNxHR, also known as VC-3.
    DnxHd,
    /// Apple ProRes. [`Track::fourcc`] tells which one, such as `apch`, if the file
    /// does.
    ProRes,
    /// CineForm, also known as VC-5.
    CineForm,
    /// Canopus HQ and HQA.
    CanopusHq,
    #[allow(missing_docs)]
    CanopusHqx,
    /// FFV1. The [configuration](Track::config) is as in Matroska.
    Ffv1,
    /// Uncompressed pictures. In AVI, [`Track::windows_format`] has the details. In
    /// MXF, [`Track::fourcc`] is there for common formats, such as `UYVY`, and for
    /// RGB the [configuration](Track::config) has pairs of bytes for the parts of a
    /// pixel: a letter, such as `R`, and the number of bits.
    ///
    /// In NUT and Y4M, [`Track::fourcc`] tells how the pixels are stored. Next to common
    /// ones such as `I420` and `422P`, there are those of NUT: `Y`, the number of planes
    /// as a digit, how often to halve the width of the colors times 10 plus the same for
    /// their height, and the number of bits. The other way round, each sample has its most
    /// significant byte first. In Y4M, the [configuration](Track::config) is the first
    /// line of the file, which has more details.
    Uncompressed,
    /// Bink of version 1.x. [`Track::fourcc`] has the version, such as `BIKi`. The
    /// [configuration](Track::config) is the flags from the header, in 32 bits with the
    /// lowest byte first.
    BinkVideo,
    /// Smacker. [`Track::fourcc`] is `SMK2` or `SMK4`. The
    /// [configuration](Track::config) is as in FFmpeg: the sizes of the four Huffman
    /// trees after unpacking, as in the header, and then the trees.
    ///
    /// Packets are as in FFmpeg too: a byte with 1 if the palette changes and 2 if the
    /// picture is a key, then the palette with red, green and blue of all 256 colors,
    /// and then the picture.
    SmackerVideo,
    /// FLI and FLC of Autodesk Animator. A packet is the whole chunk of a picture,
    /// from its size on, and the [configuration](Track::config) is the header of the
    /// file. That has 128 bytes, or 12 in some games. These have 64 levels of each
    /// color, as FLI.
    Flic,
    /// Pictures of the Amiga (`ILBM`) and changes of them. A packet is what
    /// the `FORM` chunk of a picture contains, from `ILBM` on.
    ///
    /// If there is a [configuration](Track::config), it is the contents of `ANSQ`: pairs of
    /// numbers with 16 bits, the highest byte first. The first is the number of a
    /// picture, from 1 on, and the second is how long to show it, in 1/60 seconds.
    /// Players of the time showed the pictures in this order. If the second number is
    /// 65535, they went on from the entry that the first one tells.
    Anim,
    /// AAC. If there is a [configuration](Track::config), packets are frames
    /// without a header. Otherwise each one starts with an ADTS header.
    Aac,
    /// Windows Media Audio 1. What the decoder needs is in
    /// [`Track::windows_format`]. The same goes for the other versions.
    Wma1,
    /// Windows Media Audio 2, which is also in files of later versions.
    Wma2,
    /// Windows Media Audio Professional.
    WmaPro,
    /// Windows Media Audio Lossless.
    WmaLossless,
    /// Windows Media Audio Voice.
    WmaVoice,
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
    /// FLAC. The [configuration](Track::config) is the start of a FLAC file, with
    /// `STREAMINFO`.
    Flac,
    /// Vorbis. The [configuration](Track::config) has three headers, as for Theora.
    Vorbis,
    /// Speex. In Ogg, the [configuration](Track::config) is its header.
    Speex,
    /// Nellymoser Asao in FLV.
    Nellymoser,
    /// RealAudio 1 (14.4).
    Ra144,
    /// RealAudio 2 (28.8).
    Ra288,
    /// RealAudio G2 to 10, also known as Cooker. The
    /// [configuration](Track::config) is as in the file.
    Cook,
    /// RealAudio 4 and 5 for speech, which is ACELP.net of Sipro. The size of the
    /// packets tells which of the four bit rates it is: 29, 19, 37 or 20 bytes.
    Sipr,
    /// ATRAC3 of Sony, in RealAudio 8. The [configuration](Track::config) is as in
    /// the file.
    Atrac3,
    /// G.723.1 for speech, as in files of Vivo.
    G7231,
    /// Siren 7, also known as G.722.1, as in files of Vivo 2. A packet is a frame of 40
    /// bytes.
    Siren,
    /// ADX of CRI. The [configuration](Track::config) is the header of an ADX file.
    /// Packets have whole blocks of all channels.
    Adx,
    /// HCA of CRI. The [configuration](Track::config) is the header of an HCA file, and
    /// each packet is a frame.
    Hca,
    /// ATRAC3+ of Sony. Each packet is a frame with the header that it has in files of the
    /// PSP: 0x0f, 0xd0, two bytes with the format, and four zeros. Most decoders need the
    /// frame without these 8 bytes.
    Atrac3Plus,
    /// RealAudio Lossless. The [configuration](Track::config) is the whole header
    /// from `LSD:` on.
    Ralf,
    /// Bink audio that uses the DCT. Packets start with their size after decoding, in 32
    /// bits with the lowest byte first. The same goes for the other two. In Bink, the
    /// [configuration](Track::config) is the four letters with the version, because sound
    /// in version `BIKb` is different.
    BinkAudioDct,
    /// Bink audio that uses the RDFT.
    BinkAudioRdft,
    /// Sound of Smacker, with Huffman codes.
    SmackerAudio,
    /// ADPCM of Flash.
    FlashAdpcm,
    #[allow(missing_docs)]
    ALaw,
    #[allow(missing_docs)]
    MuLaw,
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
    /// Subtitles of DivX files. Packets are as in the file, with the times as
    /// text at the start. [`Track::fourcc`] is `DXSA` if the colors have
    /// transparency, and otherwise `DXSB`.
    Xsub,
    /// A whole subtitle file, such as SRT, SSA or in MXF TTML, in a single packet. It has the
    /// times. After each [seek](crate::Reader::seek), the packet comes again.
    SubtitleFile,
    /// Text. In FLV it is in UTF-8, and the file does not tell how long to show it.
    /// In OGM, it is known how long, but not how the letters are coded. Often that
    /// is as it was usual on Windows in the country. There can be tags as in SRT.
    /// In USM and NSV, both are known, and it is in UTF-8 in most files.
    Text,
    /// Lines of SSA and ASS. In NUT, packets are mostly as in Matroska: the number of the
    /// line, and then its fields without the times. In old files, they are whole lines, from
    /// `Dialogue:` on. The [configuration](Track::config) is
    /// what comes before the lines in a file.
    Ssa,
    /// Kate, which has text with styles and pictures. The
    /// [configuration](Track::config) has all headers, as for Theora.
    Kate,
    /// Captions of North American television (CEA-608). A packet has one or more pairs
    /// of bytes, with their parity bits. For TiVo, they are of one field, and
    /// [`Track::id`] is its number, 1 or 2. Captions that are inside of the video are not
    /// listed as tracks.
    Cea608,
    /// Captions of digital television in North America (CEA-708), as in WTV and
    /// DVR-MS. A packet is one of `DTVCC`, from its header on.
    Cea708,
    /// The lines of television outside of the picture (VBI), as SMPTE ST 436 stores
    /// them. They can have teletext or captions.
    Vbi,
    /// Ancillary data of television (ANC), as SMPTE ST 436 stores it. This can have
    /// captions (CEA-608 and CEA-708), teletext, time codes and other things.
    Ancillary,
    /// Everything else. [`Track::stream_type`] and [`Track::descriptors`], or
    /// [`Track::fourcc`] and [`Track::format_tag`], or [`Track::label`], tell more.
    #[default]
    Other,
}

impl Codec {
    pub(crate) fn kind(self) -> TrackKind {
        use Codec::*;
        match self {
            H264 | H264Mvc | Hevc | Vvc | Av1 | Mpeg1Video | Mpeg2Video | Mpeg4Video | Vc1
            | MsMpeg4V1 | MsMpeg4V2 | MsMpeg4V3 | Wmv1 | Wmv2 | Wmv3 | H263 | Vp8 | Vp9 | Mjpeg
            | Vp3 | Vp5 | VivoVideo | Dv | Theora | Dirac | Uncompressed | SorensonH263 | Vp6
            | Vp6Alpha | ScreenVideo | ScreenVideo2 | Rv10 | Rv20 | Rv30 | Rv40 | Jpeg2000
            | DnxHd | ProRes | CineForm | CanopusHq | CanopusHqx | Ffv1 | BinkVideo
            | SmackerVideo | Flic | Anim => TrackKind::Video,
            Aac | AacLatm | Mp3 | Ac3 | Eac3 | Ac4 | Dts | TrueHd | Opus | Pcm | Smpte302
            | Wma1 | Wma2 | WmaPro | WmaLossless | WmaVoice | Flac | Vorbis | Speex
            | Nellymoser | FlashAdpcm | ALaw | MuLaw | Ra144 | Ra288 | Cook | Sipr | Atrac3
            | G7231 | Siren | Adx | Hca | Atrac3Plus | Ralf | BinkAudioDct | BinkAudioRdft
            | SmackerAudio => TrackKind::Audio,
            Pgs | TextSt | DvbSubtitle | Teletext | DvdSubtitle | SvcdSubtitle | CvdSubtitle
            | Xsub | SubtitleFile | Text | Ssa | Kate | Cea608 | Cea708 => TrackKind::Subtitle,
            Vbi | Ancillary | Other => TrackKind::Other,
        }
    }
}

/// What the first picture or the header of the file says about the video. It can
/// change later.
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

/// What the first frame or the header of the file says about the sound. It can
/// change later.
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
    /// The number of the track in the file. For MPEG-TS this is the PID, and
    /// for AVI, ASF, RealMedia, MXF, WTV, DVR-MS and NUT the number of the stream. Two
    /// tracks have the same one if they are mixed, as TrueHD and AC-3 are on
    /// Blu-ray discs, and both kinds of captions in WTV and DVR-MS.
    ///
    /// For program streams it is the stream ID, such as `0xe0` for video. If
    /// several tracks share that, the number of the track follows it, such as
    /// `0xbd80` for the first AC-3 track of a DVD and `0xbd20` for its first
    /// subtitles.
    ///
    /// For Ogg it is the serial number, which is random in most files.
    ///
    /// For FLV it is 8 for sound, 9 for video and 18 for text. If the track has a
    /// number other than 0, that follows it, such as `0x801`.
    ///
    /// For Bink and Smacker it is the number of the sound track, and 0 for the video.
    ///
    /// For USM it is the number of the channel, and for sound 0x100 more, for video that
    /// tells how transparent another one is 0x200 more, and for subtitles 0x300 more,
    /// together with the number of the language, which the file does not explain.
    ///
    /// For NSV it is 0 for video, 1 for sound and 2 for subtitles. For VIVO it is 1 for
    /// video, 3 for Siren and 4 for G.723.1.
    ///
    /// For sound inside DV it is the same as that of the video.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// The number of its [program](crate::Program), or 0 if there are none.
    pub fn program(&self) -> u16 {
        self.program
    }

    /// What it contains.
    pub fn kind(&self) -> TrackKind {
        self.other_kind.unwrap_or(self.codec.kind())
    }

    /// How the contents are coded.
    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// The number that stands for the codec in the program map of MPEG-TS, or in
    /// each tag of FLV if there is no [`Track::fourcc`].
    /// In GXF and LXF it is the number of the type of media. Otherwise 0.
    pub fn stream_type(&self) -> u8 {
        self.stream_type
    }

    /// The four letters that stand for the codec of a video track in AVI, OGM, ASF,
    /// WTV or DVR-MS, such as `DX50`, or of a track in FLV with Enhanced RTMP, such as
    /// `hvc1`, or in RealMedia, such as `cook`, or in NSV, such as
    /// `VP61`. For Bink and Smacker, it is the start of
    /// the file, which has the version. In NUT all kinds of tracks can have them, and those
    /// for uncompressed contents have numbers among them.
    pub fn fourcc(&self) -> Option<[u8; 4]> {
        self.fourcc
    }

    /// The number that stands for the codec of an audio track in AVI, OGM, ASF, WTV,
    /// DVR-MS or NUT (`wFormatTag`), such as 0x55 for MP3.
    pub fn format_tag(&self) -> Option<u16> {
        self.format_tag
    }

    /// The format of a track in AVI, OGM, ASF, WTV or DVR-MS, as decoders of Windows need it:
    /// `BITMAPINFOHEADER` for video, `WAVEFORMATEX` for sound, and what comes
    /// after them.
    pub fn windows_format(&self) -> Option<&[u8]> {
        self.windows_format.as_deref()
    }

    /// The name of the track, if the file tells.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// What RealMedia says about the contents, such as `audio/x-pn-realaudio`.
    pub fn mime_type(&self) -> Option<&str> {
        self.mime_type.as_deref()
    }

    /// The label of SMPTE for how the contents of a track in MXF are coded, or else
    /// for how they are stored. For WTV and DVR-MS, it is the identifier of Windows for
    /// this, as in the file (`subtype` of `AM_MEDIA_TYPE`).
    pub fn label(&self) -> Option<[u8; 16]> {
        self.label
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
    /// are left out. Tracks of ASF, WTV and DVR-MS files that are protected
    /// with DRM have no packets. Most USM files do not say that they are encrypted, but it
    /// shows in their contents.
    pub fn is_encrypted(&self) -> bool {
        self.is_encrypted
    }

    /// The subtitles in a track of teletext or DVB subtitles.
    pub fn subtitle_pages(&self) -> &[SubtitlePage] {
        &self.subtitle_pages
    }

    /// Everything that the program map says about the track, or what WTV keeps of it.
    pub fn descriptors(&self) -> &[Descriptor] {
        &self.descriptors
    }
}
