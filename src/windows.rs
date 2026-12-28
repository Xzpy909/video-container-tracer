//! `BITMAPINFOHEADER` and `WAVEFORMATEX` of Windows, which AVI and other
//! containers use to tell what a track contains.

use crate::{AudioInfo, Codec, PcmFormat};

pub(crate) fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes(bytes.try_into().ok()?))
}

pub(crate) fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// The start of `BITMAPINFO`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub fourcc: [u8; 4],
    /// What comes after the header: what the decoder needs, or a palette.
    pub extra: Vec<u8>,
}

impl Bitmap {
    pub fn parse(data: &[u8]) -> Option<Bitmap> {
        const SIZE: usize = 40;
        Some(Bitmap {
            width: u32_at(data, 4)?,
            // It is negative if the first row is at the top.
            height: (u32_at(data, 8)? as i32).unsigned_abs(),
            fourcc: data.get(16..20)?.try_into().ok()?,
            extra: data.get(SIZE..).unwrap_or(&[]).to_vec(),
        })
    }
}

/// The codec that four letters stand for.
pub(crate) fn video_codec(fourcc: [u8; 4]) -> Codec {
    match &fourcc.map(|letter| letter.to_ascii_uppercase()) {
        b"DIVX"
        | b"DX50"
        | b"XVID"
        | b"MP4V"
        | b"FMP4"
        | b"M4S2"
        | b"MP4S"
        | b"3IV2"
        | b"3IVX"
        | b"RMP4"
        | b"DIV1"
        | b"BLZ0"
        | b"DXGM"
        | b"SEDG"
        | b"SMP4"
        | b"UMP4"
        | b"WV1F"
        | b"XVIX"
        | b"HDX4"
        | b"GEOX"
        | &[4, 0, 0, 0] => Codec::Mpeg4Video,
        b"DIV3" | b"DIV4" | b"DIV5" | b"DIV6" | b"MP43" | b"MPG3" | b"COL0" | b"COL1" | b"AP41"
        | b"DVX3" => Codec::MsMpeg4V3,
        b"MP42" | b"DIV2" => Codec::MsMpeg4V2,
        b"MPG4" | b"MP41" => Codec::MsMpeg4V1,
        b"WMV1" => Codec::Wmv1,
        b"WMV2" => Codec::Wmv2,
        b"WMV3" => Codec::Wmv3,
        b"WVC1" | b"WMVA" => Codec::Vc1,
        b"H264" | b"X264" | b"AVC1" | b"DAVC" | b"VSSH" => Codec::H264,
        b"HEVC" | b"H265" | b"X265" | b"HVC1" | b"HEV1" => Codec::Hevc,
        b"AV01" => Codec::Av1,
        b"VP80" => Codec::Vp8,
        b"VP90" => Codec::Vp9,
        b"H263" | b"X263" | b"U263" | b"S263" => Codec::H263,
        b"MJPG" | b"DMB1" => Codec::Mjpeg,
        b"DVSD" | b"DVHD" | b"DVSL" | b"DVH1" | b"DV25" | b"DV50" | b"CDVC" | b"CDVH" | b"CDV5"
        | b"DVC " | b"DVCS" | b"DVCP" | b"DVIS" | b"PDVC" | b"SLDV" | b"SL25" => Codec::Dv,
        b"MPG1" | b"MPEG" | b"PIM1" | &[1, 0, 0, 0x10] => Codec::Mpeg1Video,
        b"MPG2" | b"MP2V" | b"M2V1" | b"EM2V" | &[2, 0, 0, 0x10] => Codec::Mpeg2Video,
        &[0, 0, 0, 0] | b"DIB " | b"YUY2" | b"UYVY" | b"YV12" | b"I420" | b"IYUV" => {
            Codec::Uncompressed
        }
        b"DXSB" | b"DXSA" => Codec::Xsub,
        _ => Codec::Other,
    }
}

/// The codec that the number in `WAVEFORMATEX` stands for, except for uncompressed
/// sound.
pub(crate) fn sound_codec(tag: u16) -> Codec {
    match tag {
        0x50 | 0x55 => Codec::Mp3,
        0x160 => Codec::Wma1,
        0x161 => Codec::Wma2,
        0x162 => Codec::WmaPro,
        0x163 => Codec::WmaLossless,
        0x0a | 0x0b => Codec::WmaVoice,
        0xff | 0x706d | 0x1600 | 0xa106 => Codec::Aac,
        0x1602 => Codec::AacLatm,
        0x2000 => Codec::Ac3,
        0x2001 => Codec::Dts,
        _ => Codec::Other,
    }
}

/// `WAVEFORMATEX`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Wave {
    pub tag: u16,
    pub codec: Codec,
    pub info: AudioInfo,
    pub bytes_per_second: u32,
    /// Size of what can be decoded alone.
    pub block: u32,
    /// What the decoder needs.
    pub extra: Vec<u8>,
}

impl Wave {
    pub fn parse(data: &[u8]) -> Option<Wave> {
        const EXTENSIBLE: u16 = 0xfffe;
        let mut tag = u16_at(data, 0)?;
        let channels = u16_at(data, 2)?.into();
        let sample_rate = u32_at(data, 4)?;
        let bytes_per_second = u32_at(data, 8)?;
        let block = u16_at(data, 12)?.into();
        let bits = u32::from(u16_at(data, 14).unwrap_or(0));
        let size = u16_at(data, 16).unwrap_or(0);
        let mut extra = data.get(18..).unwrap_or(&[]);
        extra = &extra[..extra.len().min(size.into())];
        if tag == EXTENSIBLE {
            // The valid bits, the places of the channels, and a GUID that starts
            // with the actual number.
            if let Some(number) = u16_at(extra, 6) {
                tag = number;
                extra = extra.get(22..).unwrap_or(&[]);
            }
        }
        let codec = match tag {
            1 | 3 if matches!(bits, 8 | 16 | 24 | 32 | 64) => Codec::Pcm,
            _ => sound_codec(tag),
        };
        let pcm = PcmFormat {
            bits,
            is_float: tag == 3,
            is_signed: bits > 8,
            is_big_endian: false,
        };
        Some(Wave {
            tag,
            codec,
            info: AudioInfo {
                channels,
                sample_rate,
                pcm: (codec == Codec::Pcm).then_some(pcm),
            },
            bytes_per_second,
            block,
            extra: extra.to_vec(),
        })
    }
}

/// Text in an unknown code page.
pub(crate) fn text(data: &[u8]) -> Option<String> {
    let end = data.iter().position(|&byte| byte == 0);
    let data = &data[..end.unwrap_or(data.len())];
    let text = match std::str::from_utf8(data) {
        Ok(text) => text.to_owned(),
        Err(_) => data.iter().map(|&byte| char::from(byte)).collect(),
    };
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensible_sound() {
        let mut data = vec![0xfe, 0xff, 6, 0, 0x80, 0xbb, 0, 0, 0, 0x94, 0x11, 0];
        data.extend([24, 0, 32, 0, 22, 0, 32, 0, 0x3f, 0, 0, 0, 3, 0, 0, 0]);
        data.extend([0; 12]);
        let wave = Wave::parse(&data).unwrap();
        assert_eq!((wave.tag, wave.codec), (3, Codec::Pcm));
        assert_eq!((wave.info.channels, wave.info.sample_rate), (6, 48000));
        assert!(wave.info.pcm.unwrap().is_float);
        assert!(wave.extra.is_empty());
    }

    #[test]
    fn names() {
        assert_eq!(text(b"Calypso\0x").as_deref(), Some("Calypso"));
        assert_eq!(text(b"Fran\xe7ais").as_deref(), Some("Français"));
        assert_eq!(text(b"\0"), None);
    }
}
