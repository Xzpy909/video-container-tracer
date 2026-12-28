//! H.264 that is stored as in MP4: with the size before each NAL unit instead of
//! start codes, and with the parameter sets in the header of the file.

use crate::{Codec, Track};

const START: [u8; 4] = [0, 0, 0, 1];

/// How many bytes the sizes have.
#[derive(Debug, Clone, Copy)]
pub(super) struct Lengths(usize);

impl Lengths {
    /// If the configuration of a track is as in MP4, converts it to NAL units with
    /// start codes.
    pub fn find(track: &mut Track) -> Option<Lengths> {
        let config = track.config.as_ref();
        let config =
            config.filter(|config| track.codec == Codec::H264 && config[..].starts_with(&[1]))?;
        let lengths = Lengths(usize::from(config.get(4)? & 3) + 1);
        let mut units = Vec::new();
        let mut rest = config.get(5..)?;
        for mask in [31, 255] {
            let (&count, after) = rest.split_first()?;
            rest = after;
            for _ in 0..count & mask {
                let (&size, after) = rest.split_first_chunk()?;
                let (unit, after) = after.split_at_checked(u16::from_be_bytes(size).into())?;
                units.extend(START);
                units.extend(unit);
                rest = after;
            }
        }
        track.config = Some(units);
        Some(lengths)
    }

    /// Replaces the sizes. If this is not possible, the data stays as it is.
    pub fn convert(&self, data: Vec<u8>) -> Vec<u8> {
        if data.starts_with(&START) || data.starts_with(&START[1..]) {
            return data;
        }
        let mut out = Vec::with_capacity(data.len() + 16);
        let mut rest = &data[..];
        while let Some((size, after)) = rest.split_at_checked(self.0).filter(|_| !rest.is_empty()) {
            let size = size
                .iter()
                .fold(0, |size, &byte| size << 8 | usize::from(byte));
            // The last one can be cut off.
            let (unit, after) = after.split_at(size.min(after.len()));
            out.extend(START);
            out.extend(unit);
            rest = after;
        }
        if out.is_empty() { data } else { out }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_become_start_codes() {
        let mut track = Track {
            codec: Codec::H264,
            config: Some(vec![1, 66, 0, 10, 0xfd, 0xe1, 0, 2, 0x67, 7, 1, 0, 1, 0x68]),
            ..Track::default()
        };
        let lengths = Lengths::find(&mut track).unwrap();
        assert_eq!(
            track.config().unwrap(),
            [0, 0, 0, 1, 0x67, 7, 0, 0, 0, 1, 0x68]
        );
        let data = lengths.convert(vec![0, 1, 9, 0, 3, 0x65, 5, 5]);
        assert_eq!(data, [0, 0, 0, 1, 9, 0, 0, 0, 1, 0x65, 5, 5]);
        assert_eq!(lengths.convert(data.clone()), data);
    }
}
