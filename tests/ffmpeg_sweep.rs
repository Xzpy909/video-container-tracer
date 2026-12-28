//! Makes files with many codecs and layouts, and compares with what `ffprobe`
//! reads from them. This needs FFmpeg:
//!
//! ```sh
//! cargo test --release --test ffmpeg_sweep -- --ignored --nocapture
//! ```

mod common;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;

use common::{crc32, open, packets};
use video_container_tracer::{Codec, Format, Packet, Reader, TrackKind};

const X264: &str = "-c:v libx264 -preset veryfast -g 25 -bf 2 -pix_fmt yuv420p";
const AAC: &str = "-c:a aac";

fn run(program: &str, arguments: &str, path: &Path) -> String {
    let mut command = Command::new(program);
    command.args(["-v", "error"]);
    command.args(arguments.split_whitespace()).arg(path);
    let output = command.output().expect("FFmpeg is not installed");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{arguments}: {errors}");
    String::from_utf8(output.stdout).unwrap()
}

fn path(name: &str) -> PathBuf {
    let name = format!("video-container-tracer-{}-{name}", std::process::id());
    std::env::temp_dir().join(name)
}

/// Makes a file and returns its contents, and what ffprobe says about them.
fn make(name: &str, seconds: u32, options: &str) -> (Vec<u8>, String) {
    let path = path(name);
    let sources = format!(
        "-y -f lavfi -i testsrc2=size=352x288:rate=25:duration={seconds} \
         -f lavfi -i sine=frequency=440:sample_rate=48000:duration={seconds}"
    );
    run("ffmpeg", &format!("{sources} {options}"), &path);
    let arguments = "-show_data_hash crc32 -of csv=p=0 \
         -show_entries packet=stream_index,pts,dts,size,flags,data_hash";
    let list = run("ffprobe", arguments, &path);
    let data = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    (data, list)
}

fn compare(name: &str, options: &str, codecs: &[Codec]) {
    let (data, list) = make(name, 3, options);
    let mut reader = open(data);
    let format = if name.ends_with(".ts") {
        Format::MpegTs
    } else {
        Format::M2ts
    };
    assert_eq!(reader.format(), format, "{name}");
    let ours: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
    assert_eq!(ours, codecs, "{name}");
    let packets = packets(&mut reader);
    for (index, track) in reader.tracks().iter().enumerate() {
        match track.kind() {
            TrackKind::Video => {
                let info = track.video().unwrap_or_else(|| panic!("{name}"));
                assert_eq!((info.width, info.height), (352, 288), "{name}");
            }
            TrackKind::Audio if track.codec() != Codec::Smpte302 => {
                let info = track.audio();
                // FFmpeg tells the number of channels in the descriptor.
                if track.codec() != Codec::Opus {
                    assert_eq!(info.unwrap().sample_rate, 48000, "{name}");
                    assert!(info.unwrap().channels > 0, "{name}");
                }
            }
            _ => {}
        }
        let start = reader
            .programs()
            .iter()
            .find(|p| p.number == track.program());
        let start = start.unwrap().start_time.unwrap() as i64;
        let ours: Vec<_> = packets.iter().filter(|p| p.track == index).collect();
        let theirs: Vec<Vec<&str>> = list
            .lines()
            .map(|line| line.split(',').collect())
            .filter(|fields: &Vec<&str>| fields[0] == index.to_string())
            .collect();
        assert_eq!(ours.len(), theirs.len(), "{name}: track {index}");
        for (packet, fields) in ours.iter().zip(&theirs) {
            let same = |time: Option<i64>, expected: &str| {
                let (Some(time), Ok(expected)) = (time, expected.parse::<i64>()) else {
                    return true;
                };
                // FFmpeg rounds the duration of sound each time.
                let time = (i128::from(time) * 9 / 100_000) as i64 + start;
                // Both can count on after the end of the range.
                (time - expected + 8).rem_euclid(1 << 33) <= 16
            };
            assert!(
                same(packet.time, fields[1]),
                "{name}: {fields:?} {:?}",
                packet.time
            );
            let decode_time = packet.decode_time.or(packet.time);
            assert!(same(decode_time, fields[2]), "{name}: {fields:?}");
            assert!(!packet.is_damaged, "{name}");
            if track.codec() == Codec::Pcm {
                continue;
            }
            assert_eq!(
                packet.data.len().to_string(),
                fields[3],
                "{name}: {fields:?}"
            );
            assert_eq!(
                packet.is_key,
                fields[4].starts_with('K'),
                "{name}: {fields:?}"
            );
            let hash = format!("CRC32:{:08x}", crc32(&packet.data));
            assert_eq!(hash, fields[5], "{name}: {fields:?}");
        }
        println!("{name}: {:?}, {} packets", track.codec(), ours.len());
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn codecs_match_ffmpeg() {
    use Codec::*;
    let sound = |options: &str| format!("{X264} {options}");
    for (name, options, codecs) in [
        ("h264_aac.ts", sound(AAC), [H264, Aac]),
        (
            "hevc.ts",
            format!("-c:v libx265 -preset ultrafast -x265-params log-level=none:keyint=25 {AAC}"),
            [Hevc, Aac],
        ),
        (
            "hevc_open.ts",
            format!(
                "-c:v libx265 -preset medium -x265-params log-level=none:keyint=25:open-gop=1:slices=4 {AAC}"
            ),
            [Hevc, Aac],
        ),
        (
            "mpeg2.ts",
            "-c:v mpeg2video -b:v 1M -bf 2 -c:a mp2".into(),
            [Mpeg2Video, Mp3],
        ),
        (
            "mpeg1.ts",
            "-c:v mpeg1video -b:v 1M -bf 2 -c:a mp2".into(),
            [Mpeg2Video, Mp3],
        ),
        (
            "mpeg4.ts",
            "-c:v mpeg4 -b:v 1M -bf 2 -c:a libmp3lame".into(),
            [Mpeg4Video, Mp3],
        ),
        (
            "h264_slices.ts",
            format!("-c:v libx264 -x264-params slices=4:interlaced=1:open-gop=1:keyint=25 {AAC}"),
            [H264, Aac],
        ),
        (
            "h264_no_aud.ts",
            format!("{X264} -bsf:v h264_metadata=aud=remove,filter_units=remove_types=6 {AAC}"),
            [H264, Aac],
        ),
        (
            "latm.ts",
            sound("-c:a aac -mpegts_flags latm"),
            [H264, AacLatm],
        ),
        ("ac3.ts", sound("-c:a ac3 -ac 6"), [H264, Ac3]),
        ("eac3.ts", sound("-c:a eac3 -ac 6"), [H264, Eac3]),
        (
            "eac3_atsc.ts",
            sound("-c:a eac3 -mpegts_flags system_b"),
            [H264, Eac3],
        ),
        ("dts.ts", sound("-c:a dca -strict -2 -ac 6"), [H264, Dts]),
        ("opus.ts", sound("-c:a libopus"), [H264, Opus]),
        (
            "s302m.ts",
            sound("-c:a s302m -strict -2 -ac 2"),
            [H264, Smpte302],
        ),
        (
            "ac3.m2ts",
            sound("-mpegts_m2ts_mode 1 -c:a ac3"),
            [H264, Ac3],
        ),
        (
            "eac3.m2ts",
            sound("-mpegts_m2ts_mode 1 -c:a eac3"),
            [H264, Eac3],
        ),
        (
            "dts.m2ts",
            sound("-mpegts_m2ts_mode 1 -c:a dca -strict -2"),
            [H264, Dts],
        ),
        (
            "truehd.m2ts",
            sound("-mpegts_m2ts_mode 1 -c:a truehd -strict -2 -ac 6"),
            [H264, TrueHd],
        ),
        (
            "pcm.m2ts",
            sound("-mpegts_m2ts_mode 1 -c:a pcm_bluray -ac 6"),
            [H264, Pcm],
        ),
        (
            "small_pes.ts",
            sound("-c:a mp2 -pes_payload_size 100"),
            [H264, Mp3],
        ),
        (
            "large_pes.ts",
            sound("-c:a mp2 -pes_payload_size 9000"),
            [H264, Mp3],
        ),
        (
            "pes_length.ts",
            sound("-c:a aac -omit_video_pes_length 0"),
            [H264, Aac],
        ),
        (
            "wrap.ts",
            sound("-c:a aac -output_ts_offset 95442"),
            [H264, Aac],
        ),
        (
            "programs.ts",
            sound("-c:a aac -program title=Moonforge:st=0 -program title=Calypso:st=1"),
            [H264, Aac],
        ),
    ] {
        compare(name, &options, &codecs);
    }
}

/// Sound that is repacked has to be decoded to the same.
#[test]
#[ignore = "needs FFmpeg"]
fn blu_ray_sound_matches_ffmpeg() {
    for (channels, codec, bits) in [
        (1, "s16be", 16),
        (2, "s24be", 24),
        (6, "s16be", 16),
        (8, "s24be", 24),
    ] {
        let name = format!("{channels}.m2ts");
        let path = path(&name);
        // Each channel is different.
        let sines: Vec<_> = (1..=channels).map(|n| format!("sin({n}000*t)/2")).collect();
        let layout = ["mono", "stereo", "", "", "", "5.1", "", "7.1"][channels - 1];
        let format = if bits == 16 { "s16" } else { "s32" };
        let options = format!(
            "-y -f lavfi -i aevalsrc={}:s=48000:c={layout}:d=1 -c:a pcm_bluray \
             -sample_fmt {format} -mpegts_m2ts_mode 1",
            sines.join("|")
        );
        run("ffmpeg", &options, &path);
        let mut reader = open(std::fs::read(&path).unwrap());
        let info = reader.tracks()[0].audio().unwrap().clone();
        assert_eq!(
            (info.channels as usize, info.pcm.unwrap().bits),
            (channels, bits)
        );
        let ours: Vec<u8> = packets(&mut reader)
            .into_iter()
            .flat_map(|p| p.data)
            .collect();
        let mut command = Command::new("ffmpeg");
        command.args(["-v", "error", "-i"]).arg(&path);
        let theirs = command.args(["-f", codec, "-"]).output().unwrap().stdout;
        assert!(!ours.is_empty() && ours == theirs, "{channels} channels");
        std::fs::remove_file(&path).unwrap();
    }
}

/// Seeks in a longer file, and compares with all packets.
#[test]
#[ignore = "needs FFmpeg"]
fn seeking_in_a_long_file() {
    for name in ["long.ts", "long.m2ts"] {
        let more = if name == "long.ts" {
            ""
        } else {
            "-mpegts_m2ts_mode 1"
        };
        let options = format!("{X264} -b:v 4M -g 100 -c:a ac3 {more}");
        let (data, _) = make(name, 120, &options);
        let mut reader = open(data);
        let duration = reader.duration().unwrap();
        assert!(
            (duration - 120_000_000_000).abs() < 100_000_000,
            "{duration}"
        );
        let all = packets(&mut reader);
        for tracks in [&[0, 1][..], &[1]] {
            reader.select(tracks);
            for time in (-1000..123_000).step_by(1370).map(|time| time * 1_000_000) {
                reader.seek(time).unwrap();
                let lead = |p: &&Packet| p.track == tracks[0] && p.is_key;
                let first = std::iter::from_fn(|| reader.next_packet().unwrap());
                let first = first.take(200).find(|p| lead(&p)).unwrap();
                let mut keys = all.iter().filter(lead);
                let start = keys.clone().next().unwrap();
                let best = keys.rfind(|key| key.time.unwrap() <= time).unwrap_or(start);
                assert_eq!(first.offset, best.offset, "{name} {time}");
            }
        }
    }
}

/// Compares an AVI file with what ffprobe reads. This also checks the order in
/// which FFmpeg shows the pictures.
fn compare_avi(name: &str, options: &str, codecs: &[Codec]) {
    let path = path(name);
    let sources = "-y -f lavfi -i testsrc2=size=352x288:rate=25:duration=4 \
         -f lavfi -i sine=frequency=440:sample_rate=48000:duration=4";
    run("ffmpeg", &format!("{sources} {options}"), &path);
    let arguments = "-show_data_hash crc32 -of csv=p=0 \
         -show_entries packet=stream_index,dts_time,size,flags,data_hash";
    let list = run("ffprobe", arguments, &path);
    let shown = "-select_streams v:0 -show_entries frame=pkt_pos -of csv=p=0";
    let shown = run("ffprobe", shown, &path);
    let mut reader = Reader::open(File::open(&path).unwrap()).unwrap();
    std::fs::remove_file(&path).unwrap();
    let ours: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
    assert_eq!(ours, codecs, "{name}");
    let duration = reader.duration().unwrap();
    assert!(
        (duration - 4_000_000_000).abs() < 200_000_000,
        "{name}: {duration}"
    );
    let packets: Vec<_> = std::iter::from_fn(|| reader.next_packet().unwrap()).collect();
    for (index, track) in reader.tracks().iter().enumerate() {
        let ours: Vec<_> = packets.iter().filter(|p| p.track == index).collect();
        let theirs: Vec<Vec<&str>> = list
            .lines()
            .map(|line| line.split(',').collect())
            .filter(|fields: &Vec<&str>| fields[0] == index.to_string())
            .collect();
        println!("{name}: {:?}, {} packets", track.codec(), ours.len());
        assert_eq!(ours.len(), theirs.len(), "{name}: track {index}");
        let is_video = track.kind() == TrackKind::Video;
        let has_all_times = ours.iter().all(|packet| packet.time.is_some());
        let mut times: Vec<_> = ours.iter().map(|p| p.time.or(p.decode_time)).collect();
        times.sort();
        for ((packet, fields), time) in ours.iter().zip(&theirs).zip(times) {
            let expected = (fields[1].parse::<f64>().unwrap() * 1e9) as i64;
            // The places of frames in chunks are not exact in FFmpeg.
            let tolerance = if is_video { 1000 } else { 30_000_000 };
            let difference = (time.unwrap() - expected).abs();
            // It multiplies the times of DTS with the size of the frames.
            let is_wrong = track.codec() == Codec::Dts;
            assert!(
                is_wrong || difference <= tolerance,
                "{name}: {fields:?} {time:?}"
            );
            assert!(packet.decode_time <= packet.time || packet.time.is_none());
            assert_eq!(packet.data.len().to_string(), fields[2], "{name}");
            assert_eq!(
                packet.is_key,
                fields[3].starts_with('K'),
                "{name}: {fields:?}"
            );
            let hash = format!("CRC32:{:08x}", crc32(&packet.data));
            assert_eq!(hash, fields[4], "{name}: {fields:?}");
        }
        if is_video && has_all_times {
            let mut ours = ours;
            ours.sort_by_key(|packet| packet.time);
            // FFmpeg means the contents of the chunk.
            let ours: Vec<_> = ours.iter().map(|p| (p.offset + 8).to_string()).collect();
            let theirs: Vec<_> = shown.lines().map(|line| line.trim_matches(',')).collect();
            assert_eq!(ours, theirs, "{name}");
        }
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn avi_matches_ffmpeg() {
    use Codec::*;
    for (name, options, codecs) in [
        (
            "mp3.avi",
            "-c:v mpeg4 -bf 2 -g 25 -c:a libmp3lame",
            [Mpeg4Video, Mp3],
        ),
        (
            "vbr.avi",
            "-c:v mpeg4 -g 25 -c:a libmp3lame -q:a 4",
            [Mpeg4Video, Mp3],
        ),
        (
            "mpeg2.avi",
            "-c:v mpeg2video -bf 2 -c:a mp2",
            [Mpeg2Video, Mp3],
        ),
        (
            "mpeg1.avi",
            "-c:v mpeg1video -bf 1 -c:a ac3",
            [Mpeg1Video, Ac3],
        ),
        (
            "h264.avi",
            "-c:v libx264 -bf 2 -pix_fmt yuv420p -c:a aac",
            [H264, Aac],
        ),
        (
            "baseline.avi",
            "-c:v libx264 -profile:v baseline -pix_fmt yuv420p -c:a aac",
            [H264, Aac],
        ),
        (
            "hevc.avi",
            "-c:v libx265 -vtag HEVC -x265-params log-level=none -c:a dca -strict -2",
            [Hevc, Dts],
        ),
        (
            "div3.avi",
            "-c:v msmpeg4 -g 25 -c:a adpcm_ms",
            [MsMpeg4V3, Other],
        ),
        (
            "mp42.avi",
            "-c:v msmpeg4v2 -g 25 -c:a pcm_s16le -ac 2",
            [MsMpeg4V2, Pcm],
        ),
        ("wmv1.avi", "-c:v wmv1 -g 25 -c:a wmav2", [Wmv1, Other]),
        ("wmv2.avi", "-c:v wmv2 -g 25 -c:a pcm_u8", [Wmv2, Pcm]),
        ("mjpeg.avi", "-c:v mjpeg -c:a pcm_f32le", [Mjpeg, Pcm]),
        (
            "huffyuv.avi",
            "-c:v huffyuv -c:a pcm_s24le -ac 6",
            [Other, Pcm],
        ),
        ("vp8.avi", "-c:v libvpx -g 25 -c:a mp2", [Vp8, Mp3]),
        (
            "raw.avi",
            "-c:v rawvideo -pix_fmt yuyv422 -c:a pcm_s16le",
            [Uncompressed, Pcm],
        ),
    ] {
        compare_avi(name, options, &codecs);
    }
}

/// FFmpeg starts another part of the file after 1 GB. This needs 2.5 GB in the
/// folder for temporary files.
#[test]
#[ignore = "needs FFmpeg"]
fn large_avi() {
    let path = path("large.avi");
    let options = "-y -f lavfi -i testsrc2=size=1920x1080:rate=25:duration=30 \
         -f lavfi -i sine=frequency=440:sample_rate=48000:duration=30 \
         -c:v rawvideo -pix_fmt yuv420p -c:a pcm_s16le";
    run("ffmpeg", options, &path);
    let length = std::fs::metadata(&path).unwrap().len();
    let mut reader = Reader::open(File::open(&path).unwrap()).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(length > 2 << 30);
    assert_eq!(reader.duration(), Some(30_000_000_000));
    let mut offsets = Vec::new();
    let mut size = 0;
    while let Some(packet) = reader.next_packet().unwrap() {
        size += packet.data.len();
        if packet.track == 0 {
            assert_eq!(packet.time, Some(offsets.len() as i64 * 40_000_000));
            offsets.push(packet.offset);
        }
    }
    assert_eq!(offsets.len(), 750);
    assert_eq!(size, 750 * 1920 * 1080 * 3 / 2 + 30 * 48000 * 2);
    for number in (0..750).step_by(33) {
        reader.seek(number as i64 * 40_000_000 + 1).unwrap();
        let first = std::iter::from_fn(|| reader.next_packet().unwrap());
        let first = first.take(100).find(|packet| packet.track == 0).unwrap();
        assert_eq!(first.offset, offsets[number]);
    }
}
