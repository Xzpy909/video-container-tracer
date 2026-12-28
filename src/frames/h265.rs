//! The units of HEVC (ITU-T H.265) and VVC (ITU-T H.266), as far as they tell
//! where pictures start.

use super::h264::pixel_aspect;
use super::video::{Role, Unit};
use crate::VideoInfo;
use crate::bits::{Bits, unescape};

#[derive(Default)]
pub(super) struct Hevc {
    pub info: Option<VideoInfo>,
}

impl Hevc {
    pub fn unit(&mut self, data: &[u8]) -> Unit {
        let &[first, second, ..] = data else {
            return Unit::default();
        };
        let kind = first >> 1 & 63;
        let layer = (first & 1) << 5 | second >> 3;
        // Other layers belong to the picture of the first one.
        if layer > 0 {
            return Unit::default();
        }
        let role = match kind {
            0..=31 if data.get(2).is_some_and(|byte| byte & 0x80 != 0) => Role::Start,
            0..=31 => Role::Picture,
            32..=35 | 39 | 41..=44 | 48..=55 => Role::Header,
            _ => Role::Other,
        };
        if kind == 33 {
            let info = sequence(&unescape(&data[2..], usize::MAX));
            self.info = info.or(self.info.take());
        }
        Unit {
            role,
            is_key: matches!(kind, 16..=23),
            ..Unit::default()
        }
    }
}

/// Reads a sequence parameter set.
fn sequence(data: &[u8]) -> Option<VideoInfo> {
    let mut bits = Bits::new(data);
    bits.skip(4)?;
    let layers = bits.read(3)?;
    bits.skip(1)?;
    skip_profile(&mut bits, layers)?;
    bits.unsigned()?;
    let chroma = bits.unsigned()?;
    let has_separate_planes = chroma == 3 && bits.flag()?;
    let width = bits.unsigned()?;
    let height = bits.unsigned()?;
    let mut crop = [0; 4];
    if bits.flag()? {
        for side in &mut crop {
            *side = bits.unsigned()?;
        }
    }
    let (across, down) = match (chroma, has_separate_planes) {
        (1, _) => (2, 2),
        (2, _) => (2, 1),
        _ => (1, 1),
    };
    let cropped = |size: u32, before: u32, after: u32, unit: u32| {
        size.checked_sub(before.checked_add(after)?.checked_mul(unit)?)
    };
    Some(VideoInfo {
        width: cropped(width, crop[0], crop[1], across)?,
        height: cropped(height, crop[2], crop[3], down)?,
        pixel_aspect: aspect_of(&mut bits, layers),
    })
}

fn skip_profile(bits: &mut Bits, layers: u32) -> Option<()> {
    bits.skip(96)?;
    let mut parts = Vec::new();
    for _ in 0..layers {
        parts.push((bits.flag()?, bits.flag()?));
    }
    if layers > 0 {
        bits.skip(2 * (8 - layers as usize))?;
    }
    for (has_profile, has_level) in parts {
        bits.skip(usize::from(has_profile) * 88 + usize::from(has_level) * 8)?;
    }
    Some(())
}

/// Goes through the rest of a sequence parameter set, up to the aspect ratio.
fn aspect_of(bits: &mut Bits, layers: u32) -> Option<(u32, u32)> {
    bits.unsigned()?;
    bits.unsigned()?;
    let order_bits = bits.unsigned().filter(|&bits| bits <= 12)? + 4;
    let count = if bits.flag()? { layers + 1 } else { 1 };
    for _ in 0..3 * count + 6 {
        bits.unsigned()?;
    }
    if bits.flag()? && bits.flag()? {
        skip_scaling_lists(bits)?;
    }
    bits.skip(2)?;
    if bits.flag()? {
        bits.skip(8)?;
        bits.unsigned()?;
        bits.unsigned()?;
        bits.skip(1)?;
    }
    let count = bits.unsigned().filter(|&count| count <= 64)?;
    let mut last = None;
    for _ in 0..count {
        last = Some(reference_set(bits, last)?);
    }
    if bits.flag()? {
        for _ in 0..bits.unsigned().filter(|&count| count <= 32)? {
            bits.skip(order_bits as usize + 1)?;
        }
    }
    bits.skip(2)?;
    match bits.flag()? && bits.flag()? {
        true => pixel_aspect(bits),
        false => None,
    }
}

fn skip_scaling_lists(bits: &mut Bits) -> Option<()> {
    for size in 0..4 {
        for _ in 0..if size == 3 { 2 } else { 6 } {
            if !bits.flag()? {
                bits.unsigned()?;
                continue;
            }
            if size > 1 {
                bits.signed()?;
            }
            for _ in 0..64.min(1 << (4 + 2 * size)) {
                bits.signed()?;
            }
        }
    }
    Some(())
}

/// Reads a set of reference pictures, which can depend on the set before it.
/// Returns their distances, first those before the picture and then those after
/// it, each from the nearest on.
fn reference_set(bits: &mut Bits, last: Option<Vec<i64>>) -> Option<Vec<i64>> {
    let mut before = Vec::new();
    let mut after = Vec::new();
    // Only the first set does not tell whether it depends on another.
    let depends = last.is_some() && bits.flag()?;
    if let Some(last) = last.filter(|_| depends) {
        let is_negative = bits.flag()?;
        let distance = i64::from(bits.unsigned()?) + 1;
        let distance = if is_negative { -distance } else { distance };
        for other in last.into_iter().chain([0]) {
            let is_used = bits.flag()?;
            if is_used || bits.flag()? {
                match other + distance {
                    0 => {}
                    distance @ ..0 => before.push(distance),
                    distance => after.push(distance),
                }
            }
        }
        before.sort_unstable_by_key(|distance| -distance);
        after.sort_unstable();
    } else {
        let counts = (bits.unsigned()?, bits.unsigned()?);
        if counts.0 > 16 || counts.1 > 16 {
            return None;
        }
        for (count, sign, list) in [(counts.0, -1, &mut before), (counts.1, 1, &mut after)] {
            let mut distance = 0;
            for _ in 0..count {
                distance += sign * (i64::from(bits.unsigned()?) + 1);
                bits.skip(1)?;
                list.push(distance);
            }
        }
    }
    before.extend(after);
    Some(before)
}

pub(super) struct Vvc;

impl Vvc {
    pub fn unit(&mut self, data: &[u8]) -> Unit {
        let &[first, second, ..] = data else {
            return Unit::default();
        };
        if first & 63 > 0 {
            return Unit::default();
        }
        let kind = second >> 3;
        let role = match kind {
            // The header of the picture is in the slice if there is only one.
            0..=11 if data.get(2).is_some_and(|byte| byte & 0x80 != 0) => Role::Start,
            0..=11 => Role::Picture,
            12..=17 | 19 | 20 | 23 => Role::Header,
            _ => Role::Other,
        };
        Unit {
            role,
            is_key: matches!(kind, 7..=9),
            ..Unit::default()
        }
    }
}
