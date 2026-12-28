//! Finds out the codec of a stream for which the container does not tell it.

use super::video::find_start_code;
use super::{Framer, Mark};
use crate::Codec;

/// Tells the codec of video from its start, or `None` if there is not enough.
pub(crate) fn video_codec(data: &[u8]) -> Option<Codec> {
    // The start of the unit before, and whether nothing else is in it.
    let mut before: Option<(u8, bool)> = None;
    let mut at = find_start_code(data, 0)?;
    loop {
        let next = find_start_code(data, at + 3)?;
        let unit = &data[at + 3..next];
        let after = data.get(next + 3);
        // The number of each slice of MPEG-2 is one more than the one before.
        let follows = |start: u8| {
            let before = before.is_some_and(|(before, _)| before == start - 1);
            before || start == 0x0f && after.is_some_and(|&after| after == 0x10)
        };
        match *unit {
            [0xb3, ..] => {
                return Some(match *data.get(next + 3)? {
                    0xb5 => Codec::Mpeg2Video,
                    _ => Codec::Mpeg1Video,
                });
            }
            // A sequence parameter set with a known profile.
            [
                0x27 | 0x47 | 0x67,
                44 | 66 | 77 | 88 | 100 | 110 | 118 | 122 | 128 | 244,
                ..,
            ] if !follows(unit[0]) => return Some(Codec::H264),
            // Video and sequence parameter sets.
            [0x40 | 0x42, 1, ..] => return Some(Codec::Hevc),
            [0xb0, ..] => return Some(Codec::Mpeg4Video),
            // A video object, and then its first layer.
            [0x20..=0x2f, ..]
                if before.is_some_and(|(before, is_empty)| before < 0x20 && is_empty) =>
            {
                return Some(Codec::Mpeg4Video);
            }
            // The Advanced Profile.
            [0x0f, 0xc0..=0xff, ..] if before.is_none() && !follows(0x0f) => {
                return Some(Codec::Vc1);
            }
            _ => {}
        }
        before = unit.first().map(|&start| (start, unit.len() == 1));
        at = next;
    }
}

/// Tells whether sound is AAC or one of MPEG-1 and MPEG-2, or `None` if there is
/// not enough.
pub(crate) fn sound_codec(data: &[u8]) -> Option<Codec> {
    [Codec::Mp3, Codec::Aac].into_iter().find(|&codec| {
        let mut framer = Framer::new(codec);
        framer.start(Mark::default());
        framer.push(data);
        framer.next_frame().is_some()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video() {
        let cases: [(&[u8], Option<Codec>); 9] = [
            (&[0, 0, 1, 0xb3, 9, 0, 0, 1, 0xb5], Some(Codec::Mpeg2Video)),
            (&[0, 0, 1, 0xb3, 9, 0, 0, 1, 0xb8], Some(Codec::Mpeg1Video)),
            (&[0, 0, 1, 0xb3, 9, 0, 0, 1], None),
            (
                &[0, 0, 0, 1, 9, 16, 0, 0, 1, 0x67, 100, 0, 0, 1],
                Some(Codec::H264),
            ),
            (
                &[0, 0, 1, 0, 0, 0, 1, 0x20, 0, 0, 0, 1],
                Some(Codec::Mpeg4Video),
            ),
            (&[0, 0, 1, 0x0f, 0xca, 0, 0, 1], Some(Codec::Vc1)),
            // Slices of MPEG-2.
            (&[0, 0, 1, 0x1f, 9, 0, 0, 1, 0x20, 9, 0, 0, 1], None),
            (&[0, 0, 1, 0x26, 9, 0, 0, 1, 0x27, 77, 0, 0, 1], None),
            (&[0, 0, 1, 0x0f, 0xca, 0, 0, 1, 0x10, 9, 0, 0, 1], None),
        ];
        for (data, codec) in cases {
            assert_eq!(video_codec(data), codec, "{data:?}");
        }
    }
}
