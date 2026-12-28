//! The names and values in script tags (AMF 0).

/// Damaged files must not fill the stack.
const MAX_DEPTH: u32 = 16;

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Value {
    Number(f64),
    Text(String),
    Object(Vec<(String, Value)>),
    /// What is not needed here.
    Other,
}

impl Value {
    /// Something in an object.
    pub fn get(&self, name: &str) -> Option<&Value> {
        let Value::Object(fields) = self else {
            return None;
        };
        fields.iter().find(|field| field.0 == name).map(|f| &f.1)
    }

    /// A number that is an integer.
    pub fn integer(&self, name: &str) -> Option<u32> {
        match self.get(name)? {
            // This limits it to the range.
            Value::Number(number) => Some(*number as u32),
            _ => None,
        }
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        match self.get(name)? {
            Value::Text(text) => Some(text),
            _ => None,
        }
    }
}

/// Reads the name of an event and its value.
pub(super) fn parse(data: &[u8]) -> Option<(String, Value)> {
    let mut script = Script(data);
    // Recordings of streams can have this first.
    loop {
        match script.value(0)? {
            Value::Text(name) if name != "@setDataFrame" => {
                return Some((name, script.value(0)?));
            }
            Value::Text(_) => {}
            _ => return None,
        }
    }
}

struct Script<'a>(&'a [u8]);

impl<'a> Script<'a> {
    fn take(&mut self, size: usize) -> Option<&'a [u8]> {
        let (data, rest) = self.0.split_at_checked(size)?;
        self.0 = rest;
        Some(data)
    }

    fn size<const N: usize>(&mut self) -> Option<usize> {
        let bytes = self.take(N)?.iter();
        Some(bytes.fold(0, |size, &byte| size << 8 | usize::from(byte)))
    }

    fn text(&mut self, size: usize) -> Option<String> {
        let text = String::from_utf8_lossy(self.take(size)?);
        Some(text.trim_end_matches('\0').to_owned())
    }

    fn value(&mut self, depth: u32) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        Some(match self.take(1)?[0] {
            0 => Value::Number(f64::from_be_bytes(self.take(8)?.try_into().ok()?)),
            1 => self.take(1).map(|_| Value::Other)?,
            2 => {
                let size = self.size::<2>()?;
                Value::Text(self.text(size)?)
            }
            3 => self.object(depth),
            5 | 6 => Value::Other,
            7 => self.take(2).map(|_| Value::Other)?,
            8 => {
                // The number of fields is often wrong.
                self.take(4)?;
                self.object(depth)
            }
            10 => {
                for _ in 0..self.size::<4>()? {
                    self.value(depth + 1)?;
                }
                Value::Other
            }
            11 => self.take(10).map(|_| Value::Other)?,
            12 => {
                let size = self.size::<4>()?;
                Value::Text(self.text(size)?)
            }
            _ => return None,
        })
    }

    /// The fields up to the end, or as far as they can be read.
    fn object(&mut self, depth: u32) -> Value {
        const END: [u8; 3] = [0, 0, 9];
        let mut fields = Vec::new();
        while !self.0.starts_with(&END) {
            let name = self.size::<2>().and_then(|size| self.text(size));
            let Some(field) = name.and_then(|name| Some((name, self.value(depth + 1)?))) else {
                return Value::Object(fields);
            };
            fields.push(field);
        }
        self.0 = &self.0[END.len()..];
        Value::Object(fields)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_after_others() {
        let mut data = b"\x02\0\x0d@setDataFrame\x02\0\x0aonMetaData\x08\0\0\0\0".to_vec();
        data.extend(b"\0\x04list\x0a\0\0\0\x02\x05\x01\x01");
        data.extend(b"\0\x04date\x0b\0\0\0\0\0\0\0\0\0\0");
        data.extend(b"\0\x05inner\x03\0\x01a\x06\0\0\x09");
        data.extend(b"\0\x05width\0\x40\x50\0\0\0\0\0\0");
        data.extend(b"\0\x04name\x0c\0\0\0\x07Calypso");
        // The end is missing.
        let (name, value) = parse(&data).unwrap();
        assert_eq!(name, "onMetaData");
        assert_eq!(value.integer("width"), Some(64));
        assert_eq!(value.text("name"), Some("Calypso"));
        assert_eq!(value.get("list"), Some(&Value::Other));
        assert_eq!(value.integer("height"), None);
    }

    #[test]
    fn deep_objects() {
        let mut data = b"\x02\0\x01a".to_vec();
        data.extend(b"\x03\0\x01a".repeat(100_000));
        assert!(matches!(parse(&data), Some((_, Value::Object(_)))));
    }
}
