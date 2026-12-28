//! Data packets. All of them have the same size. Each contains payloads, which
//! are media objects or parts of them.

use std::ops::Range;

/// A media object, such as a picture, or a part of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Payload {
    /// The number of the stream.
    pub stream: u8,
    pub is_key: bool,
    /// The number of the media object. It starts again from 0 after a while.
    pub object: u32,
    /// Where this part starts in the media object.
    pub start: u32,
    /// Size of the whole media object.
    pub size: u32,
    /// When it is shown, in milliseconds.
    pub time: u32,
    /// What else the file says about it, in the packet.
    pub extensions: Range<usize>,
    /// The contents, in the packet.
    pub data: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DataPacket {
    pub payloads: Vec<Payload>,
    /// Whether something in it is wrong, so that payloads may be missing.
    pub is_damaged: bool,
}

/// Reads numbers with the least significant byte first.
struct Fields<'a> {
    data: &'a [u8],
    at: usize,
}

impl Fields<'_> {
    fn byte(&mut self) -> Option<u8> {
        let byte = *self.data.get(self.at)?;
        self.at += 1;
        Some(byte)
    }

    /// Reads a number of 0, 1, 2 or 4 bytes, for a code from 0 to 3.
    fn number(&mut self, code: u8) -> Option<u32> {
        let size = [0, 1, 2, 4][usize::from(code & 3)];
        let mut value = 0;
        for shift in 0..size {
            value |= u32::from(self.byte()?) << (8 * shift);
        }
        Some(value)
    }

    /// Takes some bytes, up to a position.
    fn take(&mut self, size: u32, end: usize) -> Option<Range<usize>> {
        let start = self.at;
        self.at = start.checked_add(size as usize)?;
        (self.at <= end).then_some(start..self.at)
    }
}

impl DataPacket {
    /// Reads a packet. This is `None` if it is not one.
    pub fn parse(data: &[u8]) -> Option<DataPacket> {
        let mut fields = Fields { data, at: 0 };
        let mut flags = fields.byte()?;
        if flags & 0x80 != 0 {
            // Error correction, whose size can only be given in this way.
            if flags & 0x60 != 0 {
                return None;
            }
            fields.at += usize::from(flags & 15);
            // The first bit is set in some files here too, and means nothing.
            flags = fields.byte()?;
        }
        let codes = fields.byte()?;
        let length = fields.number(flags >> 5)?;
        fields.number(flags >> 1)?;
        let padding = fields.number(flags >> 3)?;
        // When it was sent, and for how long.
        let sent = fields.number(3)?;
        fields.number(2)?;
        let length = if flags >> 5 & 3 == 0 {
            data.len()
        } else {
            (length as usize).min(data.len())
        };
        let end = length.checked_sub(padding as usize)?;
        let has_several = flags & 1 != 0;
        let count = if has_several { fields.byte()? } else { 1 };
        if fields.at > end {
            return None;
        }
        let mut packet = DataPacket {
            payloads: Vec::new(),
            is_damaged: false,
        };
        let code = has_several.then_some(count >> 6);
        for _ in 0..count & 0x3f {
            if packet
                .payload(&mut fields, codes, code, sent, end)
                .is_none()
            {
                packet.is_damaged = true;
                break;
            }
        }
        (!packet.is_damaged || !packet.payloads.is_empty()).then_some(packet)
    }

    /// Reads a payload. `code` tells how its size is stored. Otherwise it goes on
    /// to the end. `sent` is when the packet was sent.
    fn payload(
        &mut self,
        fields: &mut Fields,
        codes: u8,
        code: Option<u8>,
        sent: u32,
        end: usize,
    ) -> Option<()> {
        let stream = fields.byte()?;
        let object = fields.number(codes >> 4)?;
        let start = fields.number(codes >> 2)?;
        let extra = fields.number(codes)?;
        let mut payload = Payload {
            stream: stream & 0x7f,
            is_key: stream & 0x80 != 0,
            object,
            start,
            size: 0,
            time: 0,
            extensions: 0..0,
            data: 0..0,
        };
        // Several whole media objects have another kind of header.
        let mut distance = None;
        match extra {
            // The media object is whole, and there is nothing about it.
            0 => payload.time = sent,
            1 => distance = Some(fields.byte()?),
            8.. => {
                let extra = fields.take(extra, end)?;
                let mut fields = Fields {
                    data: fields.data,
                    at: extra.start,
                };
                payload.size = fields.number(3)?;
                payload.time = fields.number(3)?;
                payload.extensions = fields.at..extra.end;
            }
            _ => return None,
        }
        let size = match code {
            Some(code) => fields.number(code)?,
            None => end.checked_sub(fields.at)? as u32,
        };
        let data = fields.take(size, end)?;
        if payload.stream == 0 {
            return None;
        }
        let Some(distance) = distance else {
            if extra == 0 {
                payload.size = size;
            }
            payload.data = data;
            self.payloads.push(payload);
            return Some(());
        };
        payload.time = start;
        payload.start = 0;
        let mut fields = Fields {
            data: fields.data,
            at: data.start,
        };
        while fields.at < data.end {
            let size = fields.byte()?.into();
            self.payloads.push(Payload {
                size,
                data: fields.take(size, data.end)?,
                ..payload.clone()
            });
            payload.object = payload.object.wrapping_add(1);
            payload.time = payload.time.wrapping_add(distance.into());
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_payload() {
        // Error correction, two bytes of padding, and a duration for the object.
        let mut data = vec![0x82, 0, 0, 0x08, 0x5d, 2, 9, 0, 0, 0, 1, 0];
        data.extend([
            0x83, 7, 0, 1, 0, 0, 10, 50, 0, 0, 0, 0x10, 0x27, 0, 0, 40, 0,
        ]);
        data.extend([5, 6, 7, 0, 0]);
        let packet = DataPacket::parse(&data).unwrap();
        assert!(!packet.is_damaged);
        let [payload] = &packet.payloads[..] else {
            panic!("wrong number of payloads");
        };
        assert_eq!((payload.stream, payload.is_key), (3, true));
        assert_eq!((payload.object, payload.start), (7, 256));
        assert_eq!((payload.size, payload.time), (50, 10_000));
        assert_eq!(data[payload.extensions.clone()], [40, 0]);
        assert_eq!(data[payload.data.clone()], [5, 6, 7]);
        assert_eq!(DataPacket::parse(&[0; 100]), None);
    }

    #[test]
    fn small_objects_together() {
        // One payload, whose size has one byte.
        let mut data = vec![0x82, 0, 0, 1, 0x5d, 9, 0, 0, 0, 1, 0, 0x41];
        // Three objects, 20 milliseconds from each other.
        data.extend([0x81, 254, 100, 0, 0, 0, 1, 20, 9]);
        data.extend([1, 7, 2, 8, 9, 3, 4, 5, 6]);
        let packet = DataPacket::parse(&data).unwrap();
        let found: Vec<_> = (packet.payloads.iter())
            .map(|payload| (payload.object, payload.time, &data[payload.data.clone()]))
            .collect();
        let expected = [
            (254, 100, &[7][..]),
            (255, 120, &[8, 9]),
            (256, 140, &[4, 5, 6]),
        ];
        assert_eq!(found, expected);
        assert!(!packet.is_damaged);
    }
}
