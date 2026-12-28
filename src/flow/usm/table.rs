//! Tables in the way of CRI (`@UTF`), which describe the streams of a file.

/// Tables that describe streams are small.
const MAX_ROWS: u32 = 64;

const START: &[u8] = b"@UTF";

/// The most significant byte comes first.
pub(super) fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..at.checked_add(2)?)?;
    bytes.try_into().ok().map(u16::from_be_bytes)
}

/// The most significant byte comes first.
pub(super) fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    bytes.try_into().ok().map(u32::from_be_bytes)
}

/// The numbers in a table, for each row with the name of their column.
pub(super) struct Table<'a> {
    rows: Vec<Vec<(&'a [u8], u64)>>,
}

impl<'a> Table<'a> {
    pub fn parse(data: &'a [u8]) -> Option<Table<'a>> {
        // Places count from after the size.
        let body = data.strip_prefix(START)?.get(4..)?;
        let place = |at| u32_at(body, at).map(|place| place as usize);
        let (rows, strings) = (place(0)?, place(4)?);
        let columns = u16_at(body, 16)?;
        let width = usize::from(u16_at(body, 18)?);
        let count = u32_at(body, 20)?.min(MAX_ROWS);
        let mut values = vec![Vec::new(); count as usize];
        let mut at = 24;
        // Where the next value in each row is.
        let mut place = 0;
        for _ in 0..columns {
            let kind = *body.get(at)?;
            let name = strings.checked_add(u32_at(body, at + 1)? as usize)?;
            let name = body.get(name..)?.split(|&byte| byte == 0).next()?;
            at += 5;
            let size = match kind & 0x1f {
                0x10 | 0x11 => 1,
                0x12 | 0x13 => 2,
                0x14 | 0x15 | 0x18 | 0x1a => 4,
                0x16 | 0x17 | 0x19 | 0x1b => 8,
                _ => return None,
            };
            // Only whole numbers are of interest.
            let is_number = matches!(kind & 0x1f, 0x10..=0x17);
            let read = |at: usize| {
                let bytes = body.get(at..at.checked_add(size)?)?;
                let number = bytes
                    .iter()
                    .fold(0, |all, &byte| all << 8 | u64::from(byte));
                is_number.then_some(number)
            };
            match kind >> 5 {
                // The same in all rows.
                1 | 3 => {
                    for row in &mut values {
                        row.extend(read(at).map(|number| (name, number)));
                    }
                    at += size;
                }
                2 => {
                    for (index, row) in values.iter_mut().enumerate() {
                        let start = index.checked_mul(width)?.checked_add(rows + place)?;
                        row.extend(read(start).map(|number| (name, number)));
                    }
                    place += size;
                }
                _ => {}
            }
        }
        Some(Table { rows: values })
    }

    /// The value of a column in the first row.
    pub fn get(&self, name: &str) -> Option<u32> {
        let mut row = self.rows.first()?.iter();
        let found = row.find(|(column, _)| *column == name.as_bytes());
        found.and_then(|&(_, number)| number.try_into().ok())
    }
}
