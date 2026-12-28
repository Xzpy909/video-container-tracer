//! What the stream types and descriptors of the program map say about a track.

use crate::ts::tables::StreamEntry;
use crate::{Codec, Descriptor, SubtitlePage, SubtitlePageKind, Track};

fn find(descriptors: &[Descriptor], tag: u8) -> Option<&[u8]> {
    let found = descriptors.iter().find(|descriptor| descriptor.tag == tag);
    found.map(|descriptor| &descriptor.data[..])
}

/// Finds one with an extended tag, which is the first byte.
fn find_extended(descriptors: &[Descriptor], extended: u8) -> Option<&[u8]> {
    let mut all = descriptors
        .iter()
        .filter(|descriptor| descriptor.tag == 0x7f);
    all.find_map(|descriptor| descriptor.data.strip_prefix(&[extended]))
}

/// The registered format, such as `HDMV` for Blu-ray discs.
pub(crate) fn registration(descriptors: &[Descriptor]) -> Option<[u8; 4]> {
    find(descriptors, 5)?.get(..4)?.try_into().ok()
}

fn codec(entry: &StreamEntry, is_bluray: bool) -> Codec {
    let all = &entry.descriptors;
    if is_bluray {
        match entry.kind {
            0x80 => return Codec::Pcm,
            0x81 => return Codec::Ac3,
            0x82 | 0x85 | 0x86 | 0xa2 => return Codec::Dts,
            0x83 => return Codec::TrueHd,
            0x84 | 0xa1 => return Codec::Eac3,
            0x90 => return Codec::Pgs,
            0x92 => return Codec::TextSt,
            _ => {}
        }
    }
    match entry.kind {
        0x01 => Codec::Mpeg1Video,
        0x02 => Codec::Mpeg2Video,
        0x03 | 0x04 => Codec::Mp3,
        0x0f => Codec::Aac,
        0x10 => Codec::Mpeg4Video,
        0x11 => Codec::AacLatm,
        0x1b => Codec::H264,
        0x20 => Codec::H264Mvc,
        0x24 => Codec::Hevc,
        0x33 => Codec::Vvc,
        0xea => Codec::Vc1,
        // As in ATSC broadcasts.
        0x81 => Codec::Ac3,
        0x87 => Codec::Eac3,
        0x8a => Codec::Dts,
        0x06 | 0x80.. => match private_codec(all) {
            // Many files have the types of Blu-ray discs without saying so.
            Codec::Other => match entry.kind {
                0x82 | 0x85 => Codec::Dts,
                0x83 => Codec::TrueHd,
                0x84 => Codec::Eac3,
                0x90 => Codec::Pgs,
                _ => Codec::Other,
            },
            codec => codec,
        },
        _ => Codec::Other,
    }
}

/// The codec of a stream whose type says nothing.
fn private_codec(descriptors: &[Descriptor]) -> Codec {
    match registration(descriptors).as_ref() {
        Some(b"AC-3") => return Codec::Ac3,
        Some(b"EAC3") => return Codec::Eac3,
        Some(b"AC-4") => return Codec::Ac4,
        Some(b"DTS1" | b"DTS2" | b"DTS3" | b"DTSH") => return Codec::Dts,
        Some(b"mlpa") => return Codec::TrueHd,
        Some(b"Opus") => return Codec::Opus,
        Some(b"BSSD") => return Codec::Smpte302,
        Some(b"HEVC") => return Codec::Hevc,
        Some(b"VVC ") => return Codec::Vvc,
        Some(b"AV01") => return Codec::Av1,
        Some(b"VC-1") => return Codec::Vc1,
        _ => {}
    }
    for descriptor in descriptors {
        match (descriptor.tag, descriptor.data.first()) {
            (0x46 | 0x56, _) => return Codec::Teletext,
            (0x59, _) => return Codec::DvbSubtitle,
            (0x6a, _) => return Codec::Ac3,
            (0x7a, _) => return Codec::Eac3,
            (0x7b, _) | (0x7f, Some(0x0e)) => return Codec::Dts,
            (0x7f, Some(0x15)) => return Codec::Ac4,
            _ => {}
        }
    }
    Codec::Other
}

pub(crate) fn language(code: &[u8]) -> Option<String> {
    let is_known = code.iter().all(u8::is_ascii_alphabetic) && code != b"und";
    is_known.then(|| String::from_utf8_lossy(code).to_ascii_lowercase())
}

fn subtitle_pages(descriptors: &[Descriptor]) -> Vec<SubtitlePage> {
    let mut pages = Vec::new();
    for descriptor in descriptors {
        match descriptor.tag {
            0x46 | 0x56 => pages.extend(descriptor.data.chunks_exact(5).map(|entry| {
                let magazine = match entry[3] & 7 {
                    0 => 8,
                    number => u16::from(number),
                };
                // Two decimal digits.
                let page = u16::from(entry[4] >> 4) * 10 + u16::from(entry[4] & 15);
                SubtitlePage {
                    language: language(&entry[..3]),
                    kind: match entry[3] >> 3 {
                        2 => SubtitlePageKind::Normal,
                        5 => SubtitlePageKind::HearingImpaired,
                        _ => SubtitlePageKind::Other,
                    },
                    number: magazine * 100 + page,
                    ancillary: None,
                }
            })),
            0x59 => pages.extend(descriptor.data.chunks_exact(8).map(|entry| SubtitlePage {
                language: language(&entry[..3]),
                kind: match entry[3] {
                    0x20..=0x26 => SubtitlePageKind::HearingImpaired,
                    _ => SubtitlePageKind::Normal,
                },
                number: u16::from_be_bytes([entry[4], entry[5]]),
                ancillary: Some(u16::from_be_bytes([entry[6], entry[7]])),
            })),
            _ => {}
        }
    }
    pages
}

/// Makes a track from an entry of a program map.
pub(crate) fn track(entry: &StreamEntry, program: u16, is_bluray: bool) -> Track {
    let descriptors = &entry.descriptors;
    let codec = codec(entry, is_bluray);
    let subtitle_pages = subtitle_pages(descriptors);
    let languages = find(descriptors, 0x0a).unwrap_or(&[]);
    let own = languages.get(..3).and_then(language);
    // Mixing type, purpose and whether there is a language, and then that.
    let more = find_extended(descriptors, 6).unwrap_or(&[]);
    let of_more = more.get(1..4).filter(|_| more[0] & 1 == 1);
    let of_page = subtitle_pages
        .first()
        .and_then(|page| page.language.clone());
    let purpose = more.first().map(|flags| flags >> 2 & 31);
    let kind = languages.get(3);
    let is_page_for =
        |kind| !subtitle_pages.is_empty() && subtitle_pages.iter().all(|page| page.kind == kind);
    Track {
        id: entry.pid.into(),
        program,
        stream_type: entry.kind,
        codec,
        config: match codec {
            Codec::Opus => find_extended(descriptors, 0x80).and_then(opus_config),
            _ => None,
        },
        video: None,
        audio: None,
        language: own.or_else(|| of_more.and_then(language)).or(of_page),
        is_for_hearing_impaired: kind == Some(&2)
            || purpose == Some(2)
            || is_page_for(SubtitlePageKind::HearingImpaired),
        is_for_visual_impaired: kind == Some(&3) || purpose == Some(1),
        is_encrypted: false,
        subtitle_pages,
        descriptors: descriptors.clone(),
        ..Track::default()
    }
}

/// Makes the header of Opus in Ogg (RFC 7845) from the number of channels.
fn opus_config(data: &[u8]) -> Option<Vec<u8>> {
    // For each number of channels from 3 on: streams, how many of them are
    // stereo, and where the channels are.
    const LAYOUTS: [(u8, u8, &[u8]); 6] = [
        (2, 1, &[0, 2, 1]),
        (2, 2, &[0, 1, 2, 3]),
        (3, 2, &[0, 4, 1, 2, 3]),
        (4, 2, &[0, 4, 1, 2, 3, 5]),
        (4, 3, &[0, 4, 1, 2, 3, 5, 6]),
        (5, 3, &[0, 6, 1, 2, 3, 4, 5, 7]),
    ];
    let channels = *data.first()?;
    let mut config = b"OpusHead\x01".to_vec();
    config.push(channels);
    config.extend([0, 0]);
    config.extend(48000u32.to_le_bytes());
    config.extend([0, 0]);
    match channels {
        1 | 2 => config.push(0),
        3..=8 => {
            let (streams, coupled, places) = LAYOUTS[usize::from(channels) - 3];
            config.extend([1, streams, coupled]);
            config.extend(places);
        }
        _ => return None,
    }
    Some(config)
}
