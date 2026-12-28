//! What the comments and the Skeleton of a file say about its tracks.

use crate::windows::u32_at;
use crate::{Track, language};

/// Reads the comments of Vorbis, which other codecs have too. Each has a name in
/// upper case, and its text.
pub(super) fn parse(data: &[u8]) -> Vec<(String, String)> {
    let mut comments = Vec::new();
    let mut read = || {
        // Who made the file.
        let mut at = 4usize.checked_add(u32_at(data, 0)? as usize)?;
        let count = u32_at(data, at)?;
        at += 4;
        for _ in 0..count {
            let start = at.checked_add(4)?;
            let end = start.checked_add(u32_at(data, at)? as usize)?;
            let text = String::from_utf8_lossy(data.get(start..end)?);
            if let Some((name, value)) = text.split_once('=') {
                comments.push((name.trim().to_ascii_uppercase(), value.trim().to_owned()));
            }
            at = end;
        }
        Some(())
    };
    // Those before a damaged one are still good.
    read();
    comments
}

/// What a file says about a stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct About {
    pub language: Option<String>,
    pub name: Option<String>,
    pub is_for_hearing_impaired: bool,
    pub is_for_visual_impaired: bool,
}

impl About {
    pub fn from_comments(comments: &[(String, String)]) -> About {
        let find = |wanted: &str| {
            let mut all = comments.iter();
            all.find_map(|(name, value)| (name == wanted && !value.is_empty()).then_some(value))
        };
        About {
            language: find("LANGUAGE").and_then(|name| language::find(name)),
            name: find("TITLE").cloned(),
            ..About::default()
        }
    }

    /// Reads a packet of the Skeleton about another stream. Returns its number.
    pub fn from_skeleton(packet: &[u8]) -> Option<(u32, About)> {
        let start = 8usize.checked_add(u32_at(packet, 8)? as usize)?;
        let serial = u32_at(packet, 12)?;
        let mut about = About::default();
        for line in String::from_utf8_lossy(packet.get(start..)?).lines() {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim();
            match &name.trim().to_ascii_lowercase()[..] {
                "language" => {
                    // There can be several, with the most important one first.
                    about.language = value.split(',').next().and_then(language::find);
                }
                "title" if !value.is_empty() => about.name = Some(value.to_owned()),
                "role" => match value {
                    "audio/audiodesc" | "text/textaudiodesc" => about.is_for_visual_impaired = true,
                    "text/captions" | "video/sign" => about.is_for_hearing_impaired = true,
                    _ => {}
                },
                _ => {}
            }
        }
        Some((serial, about))
    }

    /// Adds what a track does not say itself.
    pub fn apply(self, track: &mut Track) {
        track.language = track.language.take().or(self.language);
        track.name = track.name.take().or(self.name);
        track.is_for_hearing_impaired |= self.is_for_hearing_impaired;
        track.is_for_visual_impaired |= self.is_for_visual_impaired;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments() {
        let mut data = b"\x07\0\0\0Calypso\x03\0\0\0".to_vec();
        for text in ["language=English [eng]", "TITLE=Moonforge"] {
            data.extend((text.len() as u32).to_le_bytes());
            data.extend(text.as_bytes());
        }
        // The last one is cut off.
        data.extend(b"\xff\0\0\0ARTIST=");
        let about = About::from_comments(&parse(&data));
        assert_eq!(about.language.as_deref(), Some("eng"));
        assert_eq!(about.name.as_deref(), Some("Moonforge"));
    }

    #[test]
    fn skeleton() {
        let mut packet = b"fisbone\0\x2c\0\0\0\x05\0\0\0".to_vec();
        packet.resize(52, 0);
        packet.extend(b"Content-Type: audio/vorbis\r\nLanguage: pt-BR, en\r\n");
        packet.extend(b"Role: audio/audiodesc\r\nTitle: Whiplash\r\n");
        let (serial, about) = About::from_skeleton(&packet).unwrap();
        assert_eq!(serial, 5);
        assert_eq!(about.language.as_deref(), Some("por"));
        assert_eq!(about.name.as_deref(), Some("Whiplash"));
        assert!(about.is_for_visual_impaired && !about.is_for_hearing_impaired);
    }
}
