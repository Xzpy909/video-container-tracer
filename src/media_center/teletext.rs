//! Teletext as Windows stores it: a page with all its rows at once, instead of the
//! rows as they were sent.

/// A packet of teletext without what is for synchronization: two bytes with its
/// number, and 40 letters.
const ROW: usize = 42;

/// A page has places for this many packets. Something else follows them.
const ROWS: usize = 74;

/// `data_identifier` for teletext of a broadcaster.
const IDENTIFIER: u8 = 0x10;

/// The codes of 0 and 1 with protection against errors (Hamming 8/4). A page starts
/// with the number of its magazine and row, of which the first three bits are for the
/// magazine and the others are 0.
const ZERO: u8 = 0x15;

/// Puts the rows of a page into data units, as they are in the PES packets of a
/// broadcast (ETSI EN 300 472). Returns `None` if it is not such a page.
pub(super) fn to_units(page: &[u8]) -> Option<Vec<u8>> {
    const HEADER_ROW: [u8; 8] = [0x15, 0x02, 0x49, 0x5e, 0x64, 0x73, 0x38, 0x2f];
    if page.len() < ROW * ROWS || !HEADER_ROW.contains(&page[0]) || page[1] != ZERO {
        return None;
    }
    // The last of these four bits is for subtitles.
    let is_subtitle = page[7] & 0x80 != 0;
    let mut units = vec![IDENTIFIER];
    for row in page[..ROW * ROWS].chunks_exact(ROW) {
        // Rows that were not sent have no number.
        if row[..2] == [0, 0] {
            continue;
        }
        // The type, the size, no line of the picture, and the framing code.
        units.extend([2 + u8::from(is_subtitle), 44, 0xe0, 0xe4]);
        units.extend(row.iter().map(|byte| byte.reverse_bits()));
    }
    Some(units)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page() {
        let mut page = vec![0; ROW * ROWS + 16];
        // Page 888 with subtitles, which erases the one before.
        page[..10].copy_from_slice(&[0x15, 0x15, 0xd0, 0xd0, 0x15, 0xd0, 0x15, 0xd0, 0x73, 0x15]);
        page[20 * ROW..][..3].copy_from_slice(&[0x15, 0x8c, b'A']);
        page[21 * ROW + 2..][..40].fill(b' ');
        let units = to_units(&page).unwrap();
        assert_eq!(units.len(), 1 + 2 * 46);
        assert_eq!(units[..7], [0x10, 3, 44, 0xe0, 0xe4, 0xa8, 0xa8]);
        assert_eq!(units[47..54], [3, 44, 0xe0, 0xe4, 0xa8, 0x31, 0x82]);
        assert_eq!(to_units(&page[..100]), None);
        assert_eq!(to_units(&[0x10; 4000]), None);
    }
}
