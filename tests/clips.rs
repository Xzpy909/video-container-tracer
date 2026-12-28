//! Compares the packets of the clips in `tests/data` with what ffprobe says.

mod common;

use std::fs;

use common::{File, crc32, open, packets};
use video_container_tracer::{Codec, Format, Packet, TrackKind};

const CLIPS: [&str; 5] = ["clip.ts", "mpeg2.ts", "clip.m2ts", "clip.vob", "mpeg1.mpg"];

fn clip(name: &str) -> File {
    open(fs::read(format!("tests/data/{name}")).unwrap())
}

/// Whether nanoseconds from the start are the same as a time in the file, if
/// ffprobe found one.
fn is_same(time: Option<i64>, start: u64, expected: &str) -> bool {
    let time = time.unwrap() as i128 * 9 / 100_000;
    if expected == "N/A" {
        return true;
    }
    let expected: i128 = expected.parse().unwrap();
    (time + i128::from(start) - expected).abs() <= 1
}

fn compare(name: &str) {
    let mut reader = clip(name);
    let start = reader.programs()[0].start_time.unwrap();
    let packets = packets(&mut reader);
    let list = fs::read_to_string(format!("tests/data/{name}.packets")).unwrap();
    let mut count = 0;
    for track in 0..reader.tracks().len() {
        // FFmpeg has the tracks of program streams in the order of the packets.
        let is_video = |line: &&str| line.split(' ').nth(4) == Some("___");
        let video = list.lines().find(is_video).unwrap();
        let is_swapped = track < 2 && !video.starts_with('0');
        let number = if is_swapped { 1 - track } else { track };
        let expected: Vec<&str> = list
            .lines()
            .filter(|line| line.split(' ').next() == Some(&number.to_string()))
            .collect();
        let ours: Vec<_> = packets.iter().filter(|p| p.track == track).collect();
        assert_eq!(ours.len(), expected.len(), "track {track}");
        count += ours.len();
        for (packet, line) in ours.into_iter().zip(expected) {
            let fields: Vec<&str> = line.split(' ').collect();
            assert!(is_same(packet.time, start, fields[1]), "{line}");
            let decode_time = packet.decode_time.or(packet.time);
            assert!(is_same(decode_time, start, fields[2]), "{line}");
            assert_eq!(packet.is_key, fields[4].starts_with('K'), "{line}");
            assert!(!packet.is_damaged);
            // FFmpeg leaves uncompressed sound to its decoder.
            if reader.tracks()[track].codec() != Codec::Pcm {
                assert_eq!(packet.data.len().to_string(), fields[3], "{line}");
                assert_eq!(format!("{:08x}", crc32(&packet.data)), fields[5], "{line}");
            }
        }
    }
    assert_eq!(count, list.lines().count());
}

#[test]
fn h264_and_aac() {
    compare("clip.ts");
    let reader = clip("clip.ts");
    assert_eq!(reader.format(), Format::MpegTs);
    let program = &reader.programs()[0];
    assert_eq!(program.name.as_deref(), Some("Moonforge"));
    assert_eq!(program.provider.as_deref(), Some("Calypso"));
    let [video, audio] = reader.tracks() else {
        panic!("wrong number of tracks");
    };
    assert_eq!(
        (video.kind(), video.codec()),
        (TrackKind::Video, Codec::H264)
    );
    let info = video.video().unwrap();
    assert_eq!((info.width, info.height), (64, 48));
    assert_eq!(info.pixel_aspect, Some((1, 1)));
    assert_eq!(
        (audio.kind(), audio.codec()),
        (TrackKind::Audio, Codec::Aac)
    );
    assert_eq!(audio.language(), Some("fre"));
    let info = audio.audio().unwrap();
    assert_eq!((info.sample_rate, info.channels), (48000, 1));
    // 95 frames of 1024 samples.
    let duration = reader.duration().unwrap();
    assert!((duration - 2_026_666_667).abs() < 10, "{duration}");
}

#[test]
fn mpeg2_and_mp2() {
    compare("mpeg2.ts");
    let reader = clip("mpeg2.ts");
    assert_eq!(reader.tracks()[0].codec(), Codec::Mpeg2Video);
    let info = reader.tracks()[0].video().unwrap();
    assert_eq!(info.pixel_aspect, Some((4, 3)));
    assert_eq!(reader.tracks()[1].codec(), Codec::Mp3);
}

#[test]
fn m2ts() {
    compare("clip.m2ts");
    let mut reader = clip("clip.m2ts");
    assert_eq!(reader.format(), Format::M2ts);
    let codecs: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
    assert_eq!(codecs, [Codec::H264, Codec::Ac3, Codec::Pcm]);
    let pcm = reader.tracks()[2].audio().unwrap();
    assert_eq!((pcm.channels, pcm.sample_rate), (1, 48000));
    assert_eq!(pcm.pcm.unwrap().bits, 16);

    // A sine starts at 0 and goes up.
    reader.select(&[2]);
    let data = reader.next_packet().unwrap().unwrap().data;
    let samples = data.chunks(2).map(|s| i16::from_be_bytes([s[0], s[1]]));
    let samples: Vec<_> = samples.take(20).collect();
    assert!(samples[0] == 0 && samples.is_sorted());
    assert!(samples[19] > 1000);
}

#[test]
fn program_streams() {
    for (name, codecs) in [
        ("clip.vob", [Codec::Mpeg2Video, Codec::Ac3]),
        ("mpeg1.mpg", [Codec::Mpeg1Video, Codec::Mp3]),
    ] {
        compare(name);
        let reader = clip(name);
        assert_eq!(reader.format(), Format::MpegPs);
        let tracks = reader.tracks().iter();
        assert_eq!(tracks.map(|t| t.codec()).collect::<Vec<_>>(), codecs);
        let info = reader.tracks()[0].video().unwrap();
        assert_eq!((info.width, info.height), (64, 48));
        let aspect = if name == "clip.vob" { (4, 3) } else { (1, 1) };
        assert_eq!(info.pixel_aspect, Some(aspect));
        let duration = reader.duration().unwrap();
        assert!((duration - 2_020_000_000).abs() < 30_000_000, "{duration}");
    }
}

#[test]
fn detection() {
    for name in CLIPS {
        let data = fs::read(format!("tests/data/{name}")).unwrap();
        let expected = Some(clip(name).format());
        assert_eq!(Format::detect(&data[..2048]), expected);
    }
    assert_eq!(Format::detect(&[0; 4096]), None);
}

/// Seeks to many times, for each track, and compares with all packets.
#[test]
fn seeking() {
    for name in CLIPS {
        let mut reader = clip(name);
        let all = packets(&mut reader);
        let count = reader.tracks().len();
        for lead in 0..count {
            for time in (-100..2200).step_by(37).map(|time| time * 1_000_000) {
                let is_video = reader.tracks()[lead].kind() == TrackKind::Video;
                let selected: Vec<usize> = match is_video {
                    true => (0..count).collect(),
                    false => vec![lead],
                };
                reader.select(&selected);
                reader.seek(time).unwrap();
                let rest = packets(&mut reader);
                let first = rest.iter().find(|p| p.track == lead).unwrap();
                let mut keys = all.iter().filter(|p| p.track == lead && p.is_key);
                let first_key = keys.clone().next().unwrap();
                let best = keys.rfind(|key| key.time.unwrap() <= time);
                let best = best.unwrap_or(first_key);
                if is_video {
                    assert!(first == best, "{name} {time}");
                } else {
                    // Sound starts with a PES packet, which has several frames.
                    assert_eq!(first.offset, best.offset, "{name} {time}");
                }
                // Each track goes on to the end without a gap.
                for track in selected {
                    let of_track = |p: &&Packet| p.track == track;
                    let rest: Vec<_> = rest.iter().filter(of_track).collect();
                    let all: Vec<_> = all.iter().filter(of_track).collect();
                    assert!(all.ends_with(&rest), "{name} {track} {time}");
                }
            }
        }
    }
}
