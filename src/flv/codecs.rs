//! What can be found out from the contents of codecs that are only in FLV, or
//! that have their details in a configuration.

use crate::bits::Bits;
use crate::frames::{Pictures, aac_config, duration_of, opus_samples};
use crate::{AudioInfo, Codec, VideoInfo};

/// The size of the pictures, from the configuration or the first picture. For
/// H.264 and HEVC, the configuration has start codes.
pub(super) fn video_info(codec: Codec, config: &[u8], data: &[u8]) -> Option<VideoInfo> {
    if let Some(mut pictures) = Pictures::new(codec) {
        pictures.find(config);
        return pictures.info().cloned();
    }
    let (width, height) = match codec {
        Codec::SorensonH263 => sorenson(data)?,
        Codec::Vp6 => vp6(config, data)?,
        Codec::Vp6Alpha => vp6(config, data.get(3..)?)?,
        Codec::ScreenVideo | Codec::ScreenVideo2 => {
            let mut bits = Bits::new(data);
            let mut size = || {
                bits.skip(4)?;
                bits.read(12)
            };
            (size()?, size()?)
        }
        Codec::Vp8 if data.get(3..6) == Some(&[0x9d, 1, 0x2a]) => {
            let size =
                |at: usize| Some(u32::from(data.get(at + 1)? & 63) << 8 | u32::from(data[at]));
            (size(6)?, size(8)?)
        }
        _ => return None,
    };
    (width > 0 && height > 0).then_some(VideoInfo {
        width,
        height,
        pixel_aspect: None,
    })
}

fn sorenson(data: &[u8]) -> Option<(u32, u32)> {
    let mut bits = Bits::new(data);
    if bits.read(17)? != 1 {
        return None;
    }
    bits.skip(5 + 8)?;
    Some(match bits.read(3)? {
        0 => (bits.read(8)?, bits.read(8)?),
        1 => (bits.read(16)?, bits.read(16)?),
        2 => (352, 288),
        3 => (176, 144),
        4 => (128, 96),
        5 => (320, 240),
        6 => (160, 120),
        _ => return None,
    })
}

fn vp6(config: &[u8], data: &[u8]) -> Option<(u32, u32)> {
    let (&[first, second], rest) = data.split_first_chunk()?;
    if first & 0x80 != 0 {
        // Not a key.
        return None;
    }
    let is_simple = second >> 1 & 3 == 0;
    let has_partition = first & 1 != 0 || is_simple;
    let rest = rest.get(if has_partition { 2 } else { 0 }..)?;
    let size = |blocks: Option<&u8>, cut: u8| (u32::from(*blocks?) * 16).checked_sub(cut.into());
    let cut = *config.first()?;
    Some((size(rest.get(1), cut >> 4)?, size(rest.first(), cut & 15)?))
}

/// What the configuration of a codec says about the sound.
pub(crate) fn audio_info(codec: Codec, config: &[u8]) -> Option<AudioInfo> {
    let (channels, sample_rate) = match codec {
        Codec::Aac => return aac_config(config).map(|(info, _)| info),
        // In the header `OpusHead`.
        Codec::Opus => ((*config.get(9)?).into(), 48000),
        Codec::Flac => {
            // After the name, the header of the block, and sizes.
            let mut bits = Bits::new(config.strip_prefix(b"fLaC")?);
            bits.skip(8 * (4 + 10))?;
            let sample_rate = bits.read(20)?;
            (bits.read(3)? + 1, sample_rate)
        }
        _ => return None,
    };
    Some(AudioInfo {
        channels,
        sample_rate,
        pcm: None,
    })
}

/// How long a packet with sound lasts, if this is easy to find out.
pub(super) fn duration(
    codec: Codec,
    info: &AudioInfo,
    config: Option<&[u8]>,
    data: &[u8],
) -> Option<i64> {
    let channels = info.channels.max(1);
    let size = u32::try_from(data.len()).ok()?;
    let samples = match codec {
        Codec::Aac => aac_config(config?)?.1,
        Codec::Opus => opus_samples(data)?,
        Codec::Flac => flac_samples(data)?,
        Codec::Pcm => size / (info.pcm?.bits / 8 * channels),
        Codec::ALaw | Codec::MuLaw => size / channels,
        Codec::Nellymoser => size / (64 * channels) * 256,
        Codec::FlashAdpcm => adpcm_samples(channels, data)?,
        _ => return None,
    };
    duration_of(samples, info.sample_rate).filter(|&duration| duration > 0)
}

/// After two bits, there are blocks with a whole sample and 4095 differences.
fn adpcm_samples(channels: u32, data: &[u8]) -> Option<u32> {
    let size = u32::from(data.first()? >> 6) + 2;
    let bits = u32::try_from(data.len()).ok()? * 8 - 2;
    let block = channels * (22 + 4095 * size);
    let rest = (bits % block).checked_sub(22 * channels);
    let rest = rest.map_or(0, |rest| 1 + rest / (size * channels));
    Some(bits / block * 4096 + rest)
}

/// Reads the header of a frame (RFC 9639, section 9.1).
pub(crate) fn flac_samples(data: &[u8]) -> Option<u32> {
    if data.len() < 5 || data[0] != 0xff || data[1] & 0xfe != 0xf8 {
        return None;
    }
    // After the number of the frame, which is coded like a letter in UTF-8.
    let after = 4 + (data[4].leading_ones() as usize).max(1);
    let byte = |at: usize| data.get(at).copied().map(u32::from);
    Some(match data[2] >> 4 {
        1 => 192,
        code @ 2..=5 => 576 << (code - 2),
        6 => byte(after)? + 1,
        7 => (byte(after)? << 8 | byte(after + 1)?) + 1,
        code @ 8.. => 256 << (code - 8),
        0 => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        let size = |codec, config: &[u8], data: &[u8]| {
            video_info(codec, config, data).map(|info| (info.width, info.height))
        };
        // The start code, version 0, number 0, and 8 bits for each size.
        let data = [0, 0, 0x80, 0, 0x20, 0x18, 0];
        assert_eq!(size(Codec::SorensonH263, &[], &data), Some((64, 48)));
        let data = [0, 0, 0x80, 2, 0x80];
        assert_eq!(size(Codec::SorensonH263, &[], &data), Some((320, 240)));
        assert_eq!(
            size(Codec::ScreenVideo, &[], &[0x30, 64, 0x20, 48]),
            Some((64, 48))
        );
        let data = [0x10, 0x46, 3, 4, 3, 4];
        assert_eq!(size(Codec::Vp6, &[0x21], &data), Some((62, 47)));
        let data = [0, 0, 9, 0x10, 0x40, 0, 0, 3, 4, 3, 4];
        assert_eq!(size(Codec::Vp6Alpha, &[0], &data), Some((64, 48)));
        assert_eq!(size(Codec::Vp6, &[0], &[0x90, 0, 0, 0]), None);
    }

    #[test]
    fn samples() {
        assert_eq!(flac_samples(&[0xff, 0xf8, 0xc9, 0, 0]), Some(4096));
        let data = [0xff, 0xf8, 0x79, 0, 0xc4, 0x80, 3, 0xe7];
        assert_eq!(flac_samples(&data), Some(1000));
        // One block of two channels with 4 bits.
        let size = (2 + 2 * (22 + 4095 * 4u32)).div_ceil(8) as usize;
        assert_eq!(adpcm_samples(2, &vec![0x80; size]), Some(4096));
        assert_eq!(adpcm_samples(1, &[0x80; 3]), Some(1));
    }
}
