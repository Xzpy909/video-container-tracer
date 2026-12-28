//! How long the packets of Vorbis last (Vorbis I specification).

/// What the headers say about the sizes of blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Vorbis {
    /// Samples in a short and in a long block.
    blocks: [u32; 2],
    /// Whether each mode has long blocks.
    modes: Vec<bool>,
}

/// Reads bits as Vorbis stores them, from the least significant one on.
fn bits(data: &[u8], from: usize, count: usize) -> Option<u32> {
    (0..count).try_fold(0, |value, bit| {
        let at = from + bit;
        let bit_value = data.get(at / 8)? >> (at % 8) & 1;
        Some(value | u32::from(bit_value) << bit)
    })
}

impl Vorbis {
    pub fn parse(identification: &[u8], setup: &[u8]) -> Option<Vorbis> {
        let sizes = *identification.get(28)?;
        let (short, long) = (sizes & 15, sizes >> 4);
        if !(6..=13).contains(&short) || !(short..=13).contains(&long) {
            return None;
        }
        Some(Vorbis {
            blocks: [1 << short, 1 << long],
            modes: modes(setup)?,
        })
    }

    /// The number of samples that decoding a packet gives, and the size of its
    /// block. That depends on the block before it, which the packet only tells if
    /// it is a long one.
    pub fn samples(&self, packet: &[u8], before: Option<u32>) -> Option<(u32, u32)> {
        if bits(packet, 0, 1)? != 0 {
            return None;
        }
        let size = (usize::BITS - (self.modes.len() - 1).leading_zeros()) as usize;
        let is_long = *self.modes.get(bits(packet, 1, size)? as usize)?;
        let block = self.blocks[usize::from(is_long)];
        let before = match before {
            Some(before) => before,
            None if is_long => self.blocks[bits(packet, 1 + size, 1)? as usize],
            None => block,
        };
        Some(((before + block) / 4, block))
    }
}

/// Finds the modes at the end of the setup header. Everything before them would be
/// a lot of work to read, so this starts at the end.
fn modes(setup: &[u8]) -> Option<Vec<bool>> {
    // The size of the blocks, two numbers that are always 0, and the mapping.
    const MODE: usize = 1 + 16 + 16 + 8;
    let last = setup.iter().rposition(|&byte| byte != 0)?;
    // A bit that is always 1 is the last one.
    let end = last * 8 + 7 - setup[last].leading_zeros() as usize;
    let mut modes = Vec::new();
    let mut found = None;
    let mut at = end;
    while modes.len() < 64 {
        let Some(from) = at.checked_sub(MODE).filter(|&from| from >= 6) else {
            break;
        };
        if bits(setup, from + 1, 32)? != 0 || bits(setup, from + 33, 8)? > 63 {
            break;
        }
        at = from;
        modes.push(bits(setup, at, 1)? == 1);
        // Their number is before the first one. This can look right by chance, but
        // then it is again when there are more.
        if bits(setup, at - 6, 6)? as usize + 1 == modes.len() {
            found = Some(modes.len());
        }
    }
    modes.truncate(found?);
    modes.reverse();
    Some(modes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks() {
        // 0xb8: 256 and 2048 samples. Two modes, short and long.
        let mut identification = [0; 30];
        identification[28] = 0xb8;
        let mut stored = vec![false; 7 * 8];
        let mut add = |value: u32, count: u32| {
            stored.extend((0..count).map(|bit| value >> bit & 1 == 1));
        };
        add(1, 6);
        for (long, mapping) in [(0, 0), (1, 1)] {
            add(long, 1);
            add(0, 32);
            add(mapping, 8);
        }
        add(1, 1);
        let byte = |bits: &[bool]| {
            let bits = bits.iter().enumerate();
            bits.fold(0, |byte, (at, &bit)| byte | u8::from(bit) << at)
        };
        let setup: Vec<u8> = stored.chunks(8).map(byte).collect();
        let vorbis = Vorbis::parse(&identification, &setup).unwrap();
        assert_eq!(vorbis.modes, [false, true]);
        assert_eq!(vorbis.samples(&[0], None), Some((128, 256)));
        assert_eq!(vorbis.samples(&[0], Some(2048)), Some((576, 256)));
        // Long after short, and long after long.
        assert_eq!(vorbis.samples(&[2], None), Some((576, 2048)));
        assert_eq!(vorbis.samples(&[6], None), Some((1024, 2048)));
        assert_eq!(vorbis.samples(&[1], None), None);
    }
}
