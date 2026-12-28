//! Reads video containers, in safe Rust with no dependencies.
//!
//! [`Reader`] finds the tracks of a file and gives their pictures, sound and
//! subtitles to a decoder. It does not decode anything itself.
//!
//! The formats are:
//!
//! - MPEG transport streams, as in broadcasts (`.ts`) and on Blu-ray discs and
//!   AVCHD cameras (`.m2ts`, `.mts`), also with the header of Topfield's recorders (`.rec`)
//! - MPEG program streams (`.mpg`), as on DVDs (`.vob`), from DVD recorders
//!   (`.vro`) and on Video CDs (`.dat`)
//! - MPEG-1 and MPEG-2 video without a container (`.m2v`)
//! - AVI, also with the extensions of OpenDML and DivX (`.avi`, `.divx`)
//! - FLV, also with the codecs of Enhanced RTMP (`.flv`)
//! - ASF, which is the format of Windows Media (`.wmv`, `.wma`, `.asf`)
//! - RealMedia (`.rm`, `.rmvb`), and files with RealAudio only (`.ra`)
//! - Ogg (`.ogv`, `.ogg`), and OGM with DivX or Xvid video (`.ogm`)
//! - DV without a container (`.dv`), also with its sound
//! - GXF and LXF of servers for television (`.gxf`, `.lxf`)
//! - MXF of cameras, editing programs, broadcasters and digital cinema (`.mxf`)
//! - WTV and DVR-MS of Windows Media Center (`.wtv`, `.dvr-ms`)
//! - PVA of cards for digital television (`.pva`)
//! - Recordings of TiVo (`.ty`, `.tmf`), and what the encrypted ones (`.TiVo`) contain
//! - NUT of FFmpeg and MPlayer (`.nut`)
//! - Y4M, which is uncompressed video (`.y4m`)
//! - Bink and Smacker, the formats of films in games (`.bik`, `.smk`)
//! - FLIC of Autodesk Animator (`.fli`, `.flc`), and ANIM of the Amiga (`.anim`), also with sound
//! - PMF of the PSP (`.pmf`), and USM of CRI in many games (`.usm`)
//! - NSV (`.nsv`) and VIVO (`.viv`), early formats for video on the web
//!
//! It is written from the public specifications: ISO/IEC 11172-1 and 13818-1
//! (ITU-T H.222.0), ETSI EN 300 468, the AVI RIFF File Reference and the OpenDML
//! extensions, Adobe's specification of FLV, Enhanced RTMP, the Advanced Systems
//! Format Specification, the RealMedia File Format, RFC 3533 for Ogg, IEC 61834 and
//! SMPTE ST 314 and ST 370 for DV, SMPTE ST 360 and RDD 14 for GXF, SMPTE ST 377-1
//! and those that go with it for MXF, and those of
//! the codecs, as far as they tell where a picture or a frame of sound starts and ends.
//! RealVideo, RealAudio, OGM, LXF, TiVo, WTV, DVR-MS, Bink, Smacker, PMF, USM, NSV, VIVO,
//! Y4M and what FFmpeg adds to NUT have none that is public, so what is known about them is
//! from others.
//!
//! All times and durations are in nanoseconds.
//!
//! # Example
//!
//! ```no_run
//! use std::fs::File;
//! use video_container_tracer::{Reader, TrackKind};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let mut reader = Reader::open(File::open("clip.m2ts")?)?;
//! let mut tracks = reader.tracks().iter();
//! let video = tracks.position(|track| track.kind() == TrackKind::Video);
//! let video = video.ok_or("no video")?;
//!
//! reader.select(&[video]);
//! // Start a minute into the file.
//! reader.seek(60_000_000_000)?;
//! while let Some(packet) = reader.next_packet()? {
//!     println!("{} bytes to show at {:?} ns", packet.data.len(), packet.time);
//! }
//! # Ok(())
//! # }
//! ```

mod animation;
mod asf;
mod avi;
mod bits;
mod dv;
mod error;
mod flow;
mod flv;
mod frames;
mod language;
mod lengths;
mod media_center;
mod mxf;
mod nut;
mod ogg;
mod pes;
mod ps;
mod pva;
mod raw;
mod reader;
mod rm;
mod server;
mod source;
mod tivo;
mod track;
mod ts;
mod windows;
mod y4m;

pub use error::{Error, Result};
pub use reader::{Format, Packet, Program, Reader};
pub use track::{
    AudioInfo, Codec, Descriptor, PcmFormat, SubtitlePage, SubtitlePageKind, Track, TrackKind,
    VideoInfo,
};
