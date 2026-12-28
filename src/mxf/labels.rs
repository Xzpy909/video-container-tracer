//! What the labels of SMPTE mean that tell how pictures and sound are coded and
//! stored.

use super::klv::{Label, PREFIX};
use crate::{Codec, TrackKind};

/// How the pictures or the sound of a track are put into the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Wrapping {
    /// Each edit unit has a key of its own.
    Frame,
    /// Everything is together.
    Clip,
    Unknown,
}

/// The part of a label that tells what it is for.
fn body(label: &Label) -> &[u8] {
    match label.starts_with(&PREFIX) {
        true => &label[8..],
        false => &[],
    }
}

/// Tells how something is put into the file from the label of the essence
/// container.
pub(super) fn wrapping(label: &Label) -> Wrapping {
    let number = match body(label) {
        // These have the number for the type of the stream before it.
        [
            0x0d,
            1,
            3,
            1,
            2,
            2 | 4 | 5 | 7..=9 | 0x0f | 0x10 | 0x1f,
            _,
            number,
        ] => *number,
        // AES3 comes after the wave format.
        [0x0d, 1, 3, 1, 2, 6, number, _] => match number {
            1 | 3 => 1,
            2 | 4 => 2,
            _ => 0,
        },
        [0x0d, 1, 3, 1, 2, 1 | 3 | 0x0d | 0x0e, ..] => 1,
        // Fields of JPEG 2000 can have a key of their own.
        [0x0d, 1, 3, 1, 2, 0x0c, number, _] => match number {
            2 => 2,
            _ => 1,
        },
        [
            0x0d,
            1,
            3,
            1,
            2,
            0x0a | 0x11..=0x1e | 0x20..=0x2f,
            number,
            _,
        ] => *number,
        _ => 0,
    };
    match number {
        1 => Wrapping::Frame,
        2 => Wrapping::Clip,
        _ => Wrapping::Unknown,
    }
}

/// Tells the kind of a track from the label of what it contains.
pub(super) fn kind(label: &Label) -> Option<TrackKind> {
    // From before there were labels for it.
    const AVID: [u8; 8] = [0x80, 0x7d, 0, 0x60, 8, 0x14, 0x3e, 0x6f];
    if label.starts_with(&AVID) {
        return match label[8] {
            0x6f => Some(TrackKind::Video),
            0x78 => Some(TrackKind::Audio),
            _ => None,
        };
    }
    match body(label) {
        [1, 3, 2, 2, 1, ..] => Some(TrackKind::Video),
        [1, 3, 2, 2, 2, ..] => Some(TrackKind::Audio),
        [1, 3, 2, 2, 3, ..] => Some(TrackKind::Other),
        _ => None,
    }
}

/// Whether a track has only a time code or descriptions.
pub(super) fn is_timecode(label: &Label) -> bool {
    matches!(body(label), [1, 3, 2, 1, ..])
}

/// The codec that a label for the coding of pictures or sound stands for.
pub(super) fn coding(label: &Label) -> Codec {
    match body(label) {
        [4, 1, 2, 2, 1, 0x20, ..] => Codec::Mpeg4Video,
        [4, 1, 2, 2, 1, 0x31 | 0x32, ..] => Codec::H264,
        [4, 1, 2, 2, 1, 1..=0x10, ..] => Codec::Mpeg2Video,
        [4, 1, 2, 2, 2, ..] => Codec::Dv,
        [4, 1, 2, 2, 3, 1, ..] => Codec::Jpeg2000,
        [4, 1, 2, 2, 3, 2, ..] | [4, 1, 2, 2, 0x71, ..] => Codec::DnxHd,
        [4, 1, 2, 2, 3, 6, ..] => Codec::ProRes,
        [4, 1, 2, 2, 3, 9, ..] => Codec::Ffv1,
        // The Simple and Main Profile, and the Advanced one.
        [4, 1, 2, 2, 4, 1..=5, ..] => Codec::Wmv3,
        [4, 1, 2, 2, 4, ..] => Codec::Vc1,
        [4, 1, 2, 1, ..] => Codec::Uncompressed,
        [0x0e, 4, 2, 1, 2, 4, ..] => Codec::DnxHd,
        [0x0e, 4, 2, 1, 2, 0x11, ..] => Codec::ProRes,
        [4, 2, 2, 1, ..] => Codec::Pcm,
        [4, 2, 2, 2, 3, 1, 1, ..] => Codec::ALaw,
        [4, 2, 2, 2, 3, 2, 1, ..] => Codec::Ac3,
        [4, 2, 2, 2, 3, 2, 4..=6, ..] => Codec::Mp3,
        [4, 2, 2, 2, 3, 3, ..] | [4, 2, 2, 2, 4, 3 | 4, ..] => Codec::Aac,
        _ => Codec::Other,
    }
}

/// The codec of an essence container. Many of these can only have one.
pub(super) fn container(label: &Label, kind: Option<TrackKind>) -> Codec {
    let is_sound = kind == Some(TrackKind::Audio);
    let is_video = kind == Some(TrackKind::Video);
    match body(label) {
        [0x0d, 1, 3, 1, 2, number, stream, _] => match number {
            1 if is_sound => Codec::Pcm,
            1 if is_video => Codec::Mpeg2Video,
            2 if !is_sound => Codec::Dv,
            4 | 7 if is_sound || *stream < 0x60 && !is_video => Codec::Mp3,
            4 | 7 => Codec::Mpeg2Video,
            5 => Codec::Uncompressed,
            6 => Codec::Pcm,
            0x0a => Codec::ALaw,
            0x0c => Codec::Jpeg2000,
            0x0d => Codec::Vbi,
            0x0e => Codec::Ancillary,
            0x0f | 0x10 => Codec::H264,
            0x11 => Codec::DnxHd,
            0x12 => Codec::Vc1,
            0x13 => Codec::SubtitleFile,
            0x15 => Codec::Dirac,
            0x16 | 0x17 => Codec::Aac,
            0x18 => Codec::AacLatm,
            0x1b => Codec::CineForm,
            0x1c => Codec::ProRes,
            0x23 => Codec::Ffv1,
            _ => Codec::Other,
        },
        // Avid had only this for everything without compression.
        [0x4b, 0x46, 0x41, 0x41, 0, 0x0d, 0x4d, 0x4f] => match is_sound {
            true => Codec::Pcm,
            false => Codec::Uncompressed,
        },
        // Canopus, and Canon.
        [0x0e, 0x0f, 3, 1, 2, 0x20, 1, _] => Codec::CanopusHq,
        [0x0e, 0x0f, 3, 1, 2, 0x20, 2, _] => Codec::CanopusHqx,
        [0x0e, 0x15, 0, 4, 2, 0x10, ..] => Codec::Hevc,
        _ => Codec::Other,
    }
}

/// Whether all pictures of a codec are keys.
pub(super) fn has_only_keys(codec: Codec, label: &Label) -> bool {
    match codec {
        // AVC-Intra and similar.
        Codec::H264 => matches!(body(label), [4, 1, 2, 2, 1, 0x32, ..]),
        Codec::Jpeg2000
        | Codec::DnxHd
        | Codec::ProRes
        | Codec::Uncompressed
        | Codec::Dv
        | Codec::Mjpeg
        | Codec::CineForm
        | Codec::CanopusHq
        | Codec::CanopusHqx => true,
        _ => false,
    }
}

/// Whether sound has its most significant byte first.
pub(super) fn is_big_endian(label: &Label) -> bool {
    matches!(body(label), [4, 2, 2, 1, 0x7e, ..])
}

/// The four letters that are usual for what a label stands for.
pub(super) fn fourcc(label: &Label) -> Option<[u8; 4]> {
    Some(*match body(label) {
        [4, 1, 2, 2, 3, 6, number, _] | [0x0e, 4, 2, 1, 2, 0x11, number, _] => match number {
            1 => b"apco",
            2 => b"apcs",
            3 => b"apcn",
            4 => b"apch",
            5 => b"ap4h",
            6 => b"ap4x",
            _ => return None,
        },
        [4, 1, 2, 1, 1, 2, 1, 1] => b"UYVY",
        [4, 1, 2, 1, 1, 2, 1, 2] => b"YUY2",
        [4, 1, 2, 1, 1, 2, 2, 1] => b"v210",
        _ => return None,
    })
}
