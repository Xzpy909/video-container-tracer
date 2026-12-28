//! The header metadata: sets of properties that refer to each other. They tell which
//! tracks there are.

use std::collections::HashMap;

use super::klv::{Kind, Klv, Label, PREFIX, u16_at, u32_at, u64_at};
use super::labels;
use crate::{Codec, TrackKind};

/// The number of a package, which should be the only one in the world.
type PackageId = [u8; 32];

/// The kinds of sets that are used here.
mod kinds {
    pub const ESSENCE_GROUP: u8 = 0x05;
    pub const SEQUENCE: u8 = 0x0f;
    pub const SOURCE_CLIP: u8 = 0x11;
    pub const CONTAINER_DATA: u8 = 0x23;
    pub const PREFACE: u8 = 0x2f;
    pub const MATERIAL_PACKAGE: u8 = 0x36;
    pub const SOURCE_PACKAGE: u8 = 0x37;
    pub const TRACK: u8 = 0x3b;
    pub const MULTIPLE_DESCRIPTOR: u8 = 0x44;
    pub const CRYPTO_CONTEXT: u8 = 0x04;
}

/// The names of properties whose tags are different in each file.
mod names {
    pub const SUB_DESCRIPTORS: [u8; 8] = [6, 1, 1, 4, 6, 0x10, 0, 0];
    pub const SPOKEN_LANGUAGE: [u8; 8] = [3, 1, 1, 2, 3, 0x15, 0, 0];
    pub const TEXT_LANGUAGES: [[u8; 8]; 2] =
        [[3, 1, 1, 2, 2, 0x16, 0, 0], [3, 1, 1, 2, 2, 0x14, 0, 0]];
    pub const SONY_MPEG4: [u8; 8] = [0x0e, 6, 6, 2, 2, 1, 0, 0];
    pub const FFV1: [u8; 8] = [4, 1, 6, 0x0c, 1, 0, 0, 0];
    pub const SOURCE_CONTAINER: [u8; 8] = [6, 1, 1, 2, 2, 0, 0, 0];
}

/// A track whose contents are in this file.
#[derive(Debug, Clone, Default)]
pub(super) struct FileTrack {
    pub id: u32,
    /// The end of the keys of its contents.
    pub number: u32,
    /// The number of its essence container.
    pub body_id: Option<u32>,
    pub index_id: u32,
    /// Edit units in some seconds.
    pub rate: (u32, u32),
    pub kind: Option<TrackKind>,
    pub name: Option<String>,
    pub language: Option<String>,
    pub descriptor: Option<Descriptor>,
    /// The edit unit that is shown first.
    pub start: i64,
    /// How long it plays, in nanoseconds.
    pub duration: Option<i64>,
}

/// What a file says about the pictures or the sound of a track.
#[derive(Debug, Clone, Default)]
pub(super) struct Descriptor {
    pub container: Label,
    pub coding: Label,
    /// In edit units.
    pub duration: Option<u64>,
    pub rate: (u32, u32),
    pub width: u32,
    pub height: u32,
    /// Whether the height is that of a field.
    pub has_fields: bool,
    /// Width and height of the picture in relation to each other.
    pub aspect: Option<(u32, u32)>,
    /// How many bits a part of a pixel has.
    pub depth: u32,
    pub subsampling: (u32, u32),
    pub pixel_layout: Option<Vec<u8>>,
    pub config: Option<Vec<u8>>,
    pub sample_rate: u32,
    pub channels: u32,
    pub bits: u32,
    /// Bytes of a sample of all channels.
    pub block: u32,
    /// Whether there are two pictures for each edit unit, one for each eye.
    pub is_stereoscopic: bool,
    pub is_encrypted: bool,
}

impl Descriptor {
    /// The height of a picture with both of its fields.
    pub fn full_height(&self) -> u32 {
        let fields = if self.has_fields { 2 } else { 1 };
        self.height.saturating_mul(fields)
    }

    pub fn codec(&self, kind: Option<TrackKind>) -> Codec {
        let of_container = labels::container(&self.container, kind);
        let coding = labels::coding(&self.coding);
        match coding {
            Codec::Other => of_container,
            // Files of all kinds have the label for A-law, because that is the
            // default of the standard.
            Codec::ALaw if of_container == Codec::Pcm => Codec::Pcm,
            // It does not tell how it is divided.
            Codec::Aac if of_container == Codec::AacLatm => of_container,
            // Old files have only this for pictures of any kind.
            Codec::Uncompressed if of_container != Codec::Other => of_container,
            coding => coding,
        }
    }
}

struct Set {
    kind: u8,
    items: Vec<(u16, Vec<u8>)>,
}

impl Set {
    fn get(&self, tag: u16) -> Option<&[u8]> {
        let item = self.items.iter().find(|item| item.0 == tag)?;
        Some(&item.1)
    }

    fn number(&self, tag: u16) -> Option<u32> {
        match self.get(tag)? {
            &[byte] => Some(byte.into()),
            &[high, low] => Some(u16::from_be_bytes([high, low]).into()),
            data => u32_at(data, 0),
        }
    }

    /// A length or a position, unless it is unknown.
    fn position(&self, tag: u16) -> Option<i64> {
        let position = u64_at(self.get(tag)?, 0)? as i64;
        // Avid and others use this if they do not know it.
        (position != -1 && position != i64::MAX).then_some(position)
    }

    fn ratio(&self, tag: u16) -> Option<(u32, u32)> {
        let data = self.get(tag)?;
        let ratio = (u32_at(data, 0)?, u32_at(data, 4)?);
        (ratio.0 > 0 && ratio.1 > 0).then_some(ratio)
    }

    fn label(&self, tag: u16) -> Option<Label> {
        self.get(tag)?.try_into().ok()
    }

    fn package(&self, tag: u16) -> Option<PackageId> {
        self.get(tag)?.try_into().ok()
    }

    fn text(&self, tag: u16) -> Option<String> {
        text(self.get(tag)?)
    }
}

/// Text in UTF-16.
fn text(data: &[u8]) -> Option<String> {
    let units = data
        .chunks_exact(2)
        .map(|unit| u16::from_be_bytes([unit[0], unit[1]]));
    let units: Vec<u16> = units.take_while(|&unit| unit != 0).collect();
    let text = String::from_utf16_lossy(&units);
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// The numbers in a list, all with 16 bytes.
fn list(data: &[u8]) -> impl Iterator<Item = Label> {
    let labels = data.get(8..).unwrap_or(&[]).chunks_exact(16);
    labels.filter_map(|label| label.try_into().ok())
}

/// Everything in the header metadata.
#[derive(Default)]
pub(super) struct Metadata {
    sets: Vec<Set>,
    /// Where each set is in `sets`.
    places: HashMap<Label, usize>,
    /// What the tags stand for.
    tags: Vec<(u16, Label)>,
}

impl Metadata {
    pub fn parse(data: &[u8]) -> Metadata {
        let mut metadata = Metadata::default();
        let mut at = 0;
        while let Some(klv) = Klv::parse_any(&data[at..], 0) {
            let value = &data[at + klv.value as usize..];
            let size = value.len().min(klv.length.try_into().unwrap_or(usize::MAX));
            let value = &value[..size];
            match klv.kind() {
                Kind::Primer => {
                    let entries = value.get(8..).unwrap_or(&[]).chunks_exact(18);
                    let entries = entries
                        .filter_map(|entry| Some((u16_at(entry, 0)?, entry[2..].try_into().ok()?)));
                    metadata.tags = entries.collect();
                }
                Kind::Set => metadata.add(&klv.key, value),
                _ => {}
            }
            at += klv.value as usize + size;
        }
        metadata
    }

    fn add(&mut self, key: &Label, mut data: &[u8]) {
        const STRUCTURE: [u8; 6] = [0x0d, 1, 1, 1, 1, 1];
        const CRYPTO: [u8; 6] = [0x0d, 1, 4, 1, 2, 2];
        let kind = match key[8..14] {
            _ if key[8..14] == STRUCTURE => key[14],
            _ if key[8..14] == CRYPTO => kinds::CRYPTO_CONTEXT,
            _ => return,
        };
        let mut items = Vec::new();
        while let (Some(tag), Some(size)) = (u16_at(data, 0), u16_at(data, 2)) {
            let value = &data[4..];
            let (value, rest) = value.split_at(value.len().min(size.into()));
            items.push((tag, value.to_vec()));
            data = rest;
        }
        let set = Set { kind, items };
        if let Some(id) = set.label(0x3c0a) {
            self.places.insert(id, self.sets.len());
        }
        self.sets.push(set);
    }

    fn of_kind(&self, kind: u8) -> impl Iterator<Item = &Set> {
        self.sets.iter().filter(move |set| set.kind == kind)
    }

    fn find(&self, id: &Label) -> Option<&Set> {
        self.sets.get(*self.places.get(id)?)
    }

    /// The set that a property refers to.
    fn follow(&self, set: &Set, tag: u16) -> Option<&Set> {
        self.find(&set.label(tag)?)
    }

    /// The sets that a property refers to.
    fn follow_all(&self, set: &Set, tag: u16) -> Vec<&Set> {
        let ids = list(set.get(tag).unwrap_or(&[]));
        ids.filter_map(|id| self.find(&id)).collect()
    }

    /// The tag of a property that does not have the same one in all files.
    fn tag(&self, name: &[u8; 8]) -> Option<u16> {
        let is_name = |label: &Label| label.starts_with(&PREFIX) && label[8..] == *name;
        let found = self.tags.iter().find(|(_, label)| is_name(label));
        found.map(|&(tag, _)| tag)
    }

    /// The tracks whose contents are in this file.
    pub fn tracks(&self) -> Vec<FileTrack> {
        let mut tracks = Vec::new();
        for package in self.of_kind(kinds::SOURCE_PACKAGE) {
            let id = package.package(0x4401);
            let mut data = self.of_kind(kinds::CONTAINER_DATA);
            let has_data = self.of_kind(kinds::CONTAINER_DATA).next().is_some();
            let data = data.find(|data| id.is_some() && data.package(0x2701) == id);
            let descriptor = self.follow(package, 0x4701);
            // Others are for tapes and files that this one was made from.
            let is_here = match has_data {
                true => data.is_some(),
                false => descriptor.is_some_and(|set| set.get(0x3004).is_some()),
            };
            if !is_here {
                continue;
            }
            let mut found = Vec::new();
            for set in self.follow_all(package, 0x4403) {
                if set.kind != kinds::TRACK {
                    continue;
                }
                let sequence = self.follow(set, 0x4803);
                let label = sequence.and_then(|sequence| sequence.label(0x0201));
                let number = set.number(0x4804).unwrap_or(0);
                if label.is_some_and(|label| labels::is_timecode(&label)) {
                    continue;
                }
                let mut track = FileTrack {
                    id: set.number(0x4801).unwrap_or(0),
                    number,
                    body_id: data.and_then(|data| data.number(0x3f07)),
                    index_id: data.and_then(|data| data.number(0x3f06)).unwrap_or(0),
                    rate: set.ratio(0x4b01).unwrap_or((0, 1)),
                    kind: label.and_then(|label| labels::kind(&label)),
                    name: set.text(0x4802),
                    start: set.position(0x4b02).unwrap_or(0),
                    ..FileTrack::default()
                };
                if let Some(id) = id {
                    self.apply_material(&id, &mut track);
                }
                found.push(track);
            }
            let is_only = found.len() == 1;
            for track in &mut found {
                self.describe(descriptor, is_only, track);
            }
            tracks.extend(found);
        }
        tracks
    }

    /// Finds the descriptor of a track.
    fn describe(&self, descriptor: Option<&Set>, is_only: bool, track: &mut FileTrack) {
        let Some(descriptor) = descriptor else {
            return;
        };
        let mut candidates = vec![descriptor];
        if descriptor.kind == kinds::MULTIPLE_DESCRIPTOR {
            candidates = self.follow_all(descriptor, 0x3f01);
        }
        let of_track = |set: &&&Set| set.number(0x3006) == Some(track.id);
        let has_kind = |set: &&&Set| {
            let kind = match () {
                _ if set.get(0x3203).is_some() => TrackKind::Video,
                _ if set.get(0x3d03).is_some() || set.get(0x3d07).is_some() => TrackKind::Audio,
                _ => TrackKind::Other,
            };
            is_only || track.kind == Some(kind)
        };
        let mut all = candidates.iter();
        let found = all
            .clone()
            .find(of_track)
            .or_else(|| all.find(has_kind).filter(|_| candidates.len() == 1))
            .or_else(|| {
                let mut same = candidates.iter().filter(has_kind);
                same.next().filter(|_| same.next().is_none())
            });
        let Some(set) = found else {
            return;
        };
        track.language = self.language(set);
        track.descriptor = Some(self.descriptor(set, track.kind));
    }

    fn descriptor(&self, set: &Set, kind: Option<TrackKind>) -> Descriptor {
        let coding = match kind {
            Some(TrackKind::Audio) => set.label(0x3d06),
            _ => set.label(0x3201),
        };
        let mut container = set.label(0x3004).unwrap_or_default();
        let is_encrypted = container.starts_with(&PREFIX)
            && matches!(container[8..], [0x0d, 1, 3, 1, 2, 0x0b, ..]);
        if is_encrypted {
            // Another set tells what it was before.
            let tag = self.tag(&names::SOURCE_CONTAINER);
            let mut contexts = self.of_kind(kinds::CRYPTO_CONTEXT);
            let source = contexts.find_map(|context| context.label(tag?));
            container = source.unwrap_or(container);
        }
        let extra = [names::SONY_MPEG4, names::FFV1].iter().find_map(|name| {
            let tag = self.tag(name)?;
            let mut sets = vec![set];
            sets.extend(self.sub_descriptors(set));
            sets.iter().find_map(|set| set.get(tag))
        });
        // The size of what is shown, or else of what is there.
        let size = |tags: [u16; 3]| {
            let mut sizes = tags.iter().filter_map(|&tag| set.number(tag));
            sizes.find(|&size| size > 0).unwrap_or(0)
        };
        let sample_rate = set.ratio(0x3d03).map_or(0, |(rate, per)| rate / per);
        const STEREOSCOPIC: u8 = 0x63;
        let subs = self.sub_descriptors(set);
        Descriptor {
            container,
            coding: coding.or(set.label(0x3005)).unwrap_or_default(),
            duration: set
                .position(0x3002)
                .and_then(|duration| duration.try_into().ok())
                .filter(|&duration| duration > 0),
            rate: set.ratio(0x3001).unwrap_or((0, 1)),
            width: size([0x3209, 0x3205, 0x3203]),
            height: size([0x3208, 0x3204, 0x3202]),
            has_fields: matches!(set.number(0x320c), Some(1 | 4)),
            aspect: set.ratio(0x320e),
            depth: set.number(0x3301).unwrap_or(0),
            subsampling: (
                set.number(0x3302).unwrap_or(0),
                set.number(0x3308).unwrap_or(1),
            ),
            pixel_layout: set.get(0x3401).map(<[u8]>::to_vec),
            config: extra.map(<[u8]>::to_vec),
            sample_rate,
            channels: set.number(0x3d07).unwrap_or(0),
            bits: set.number(0x3d01).unwrap_or(0),
            block: set.number(0x3d0a).unwrap_or(0),
            is_stereoscopic: subs.iter().any(|set| set.kind == STEREOSCOPIC),
            is_encrypted,
        }
    }

    fn sub_descriptors(&self, set: &Set) -> Vec<&Set> {
        let tag = self.tag(&names::SUB_DESCRIPTORS);
        tag.map_or(Vec::new(), |tag| self.follow_all(set, tag))
    }

    /// The language of sound or subtitles as on the web, such as `en-US`.
    fn language(&self, set: &Set) -> Option<String> {
        let find = |name| {
            let tag = self.tag(name)?;
            let subs = self.sub_descriptors(set);
            let mut sets = std::iter::once(set).chain(subs);
            // Some write this in ASCII and others in UTF-16.
            sets.find_map(|set| {
                let data = set.get(tag)?;
                match data.first() {
                    Some(0) | None => text(data),
                    _ => crate::windows::text(data),
                }
            })
        };
        let mut names = std::iter::once(&names::SPOKEN_LANGUAGE).chain(&names::TEXT_LANGUAGES);
        // There can be several, but the first one is the most important.
        let found = names.find_map(find)?;
        crate::language::code(found.split([',', ' ']).next()?)
    }

    /// Looks at how a track is used in what the file shows: from where on, for how
    /// long, and with which name.
    fn apply_material(&self, package: &PackageId, track: &mut FileTrack) {
        let preface = self.of_kind(kinds::PREFACE).next();
        let primary = preface.and_then(|preface| self.follow(preface, 0x3b08));
        let primary = primary.filter(|set| set.kind == kinds::MATERIAL_PACKAGE);
        let others = self.of_kind(kinds::MATERIAL_PACKAGE);
        for material in primary.into_iter().chain(others) {
            for set in self.follow_all(material, 0x4403) {
                let Some(sequence) = self.follow(set, 0x4803) else {
                    continue;
                };
                let parts = match sequence.kind {
                    kinds::SEQUENCE => self.follow_all(sequence, 0x1001),
                    _ => vec![sequence],
                };
                let clips = parts.iter().flat_map(|part| match part.kind {
                    // The same with several qualities.
                    kinds::ESSENCE_GROUP => self.follow_all(part, 0x0501),
                    kinds::SOURCE_CLIP => vec![*part],
                    _ => Vec::new(),
                });
                let mut clips = clips.filter(|clip| {
                    clip.package(0x1101).as_ref() == Some(package)
                        && clip.number(0x1102) == Some(track.id)
                });
                let Some(clip) = clips.next() else {
                    continue;
                };
                track.name = set.text(0x4802).or(track.name.take());
                // With several parts, the contents are shown as they are stored.
                if parts.len() > 1 {
                    return;
                }
                let rate = set.ratio(0x4b01).unwrap_or(track.rate);
                let start = clip.position(0x1201).unwrap_or(0);
                track.start = track.start.saturating_add(scale(start, rate, track.rate));
                let duration = sequence.position(0x0202).or(clip.position(0x0202));
                let duration = duration.map(|duration| scale(duration, rate, (1_000_000_000, 1)));
                track.duration = duration.filter(|&duration| duration > 0);
                return;
            }
        }
    }
}

/// Converts a number of units, of which there are some in a second.
pub(super) fn scale(count: i64, from: (u32, u32), to: (u32, u32)) -> i64 {
    let divisor = i128::from(from.0) * i128::from(to.1);
    if divisor == 0 {
        return 0;
    }
    let count = i128::from(count) * i128::from(from.1) * i128::from(to.0);
    let count = (count + divisor / 2).div_euclid(divisor);
    count.clamp(i64::MIN.into(), i64::MAX.into()) as i64
}
