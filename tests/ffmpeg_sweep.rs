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

use common::{File as Opened, crc32, open, packets, with_sizes};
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

/// Makes a file and returns its contents, what ffprobe says about them, and the
/// ID of each track as in a program stream.
fn make(name: &str, seconds: u32, options: &str) -> (Vec<u8>, String, Vec<u32>) {
    let path = path(name);
    let sources = format!(
        "-y -f lavfi -i testsrc2=size=352x288:rate=25:duration={seconds} \
         -f lavfi -i sine=frequency=440:sample_rate=48000:duration={seconds}"
    );
    run("ffmpeg", &format!("{sources} {options}"), &path);
    let arguments = "-show_data_hash crc32 -of csv=p=0 \
         -show_entries packet=stream_index,pts,dts,size,flags,data_hash";
    let list = run("ffprobe", arguments, &path);
    let ids = run(
        "ffprobe",
        "-show_entries stream=id -of default=nw=1:nk=1",
        &path,
    );
    let ids = ids.lines().map(|id| {
        // Tracks of DVDs have the number after the ID of the stream.
        match u32::from_str_radix(id.trim_start_matches("0x"), 16) {
            Ok(id @ 0x20..=0xff) => id | 0xbd00,
            Ok(id) => id & 0xff,
            Err(_) => 0,
        }
    });
    let ids = ids.collect();
    let data = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    (data, list, ids)
}

fn compare(name: &str, options: &str, codecs: &[Codec]) {
    let (data, list, ids) = make(name, 3, options);
    let mut reader = open(data);
    let format = match name.rsplit('.').next() {
        Some("ts") => Format::MpegTs,
        Some("m2ts") => Format::M2ts,
        Some("m2v") => Format::MpegVideo,
        _ => Format::MpegPs,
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
                    let is_cd = options.contains("vcd");
                    let rate = if is_cd { 44100 } else { 48000 };
                    assert_eq!(info.unwrap().sample_rate, rate, "{name}");
                    assert!(info.unwrap().channels > 0, "{name}");
                }
            }
            _ => {}
        }
        let start = reader
            .programs()
            .iter()
            .find(|p| p.number == track.program());
        let start = start.unwrap().start_time.unwrap_or(0) as i64;
        let ours: Vec<_> = packets.iter().filter(|p| p.track == index).collect();
        let theirs = match format {
            Format::MpegPs => ids.iter().position(|&id| id == track.id()).unwrap(),
            _ => index,
        };
        let theirs: Vec<Vec<&str>> = list
            .lines()
            .map(|line| line.split(',').collect())
            .filter(|fields: &Vec<&str>| fields[0] == theirs.to_string())
            .collect();
        assert_eq!(ours.len(), theirs.len(), "{name}: track {index}");
        for (number, (packet, fields)) in ours.iter().zip(&theirs).enumerate() {
            let same = |time: Option<i64>, expected: &str| {
                let (Some(time), Ok(expected)) = (time, expected.parse::<i64>()) else {
                    return true;
                };
                // FFmpeg rounds the duration of sound each time.
                let time = (i128::from(time) * 9 / 100_000) as i64 + start;
                // Both can count on after the end of the range.
                (time - expected + 8).rem_euclid(1 << 33) <= 16
            };
            // If only the first bytes of a frame are in a packet, FFmpeg gives it the
            // time of the next one.
            let next = theirs.get(number + 1);
            // Without a container, it only guesses.
            let is_unclear =
                format == Format::MpegVideo || next.is_some_and(|next| next[1] == fields[1]);
            assert!(
                is_unclear || same(packet.time, fields[1]),
                "{name}: {fields:?} {:?}",
                packet.time
            );
            let decode_time = packet.decode_time.or(packet.time);
            assert!(
                is_unclear || same(decode_time, fields[2]),
                "{name}: {fields:?} {decode_time:?}"
            );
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
        (
            "mpeg1.mpg",
            "-c:v mpeg1video -b:v 1M -bf 2 -c:a mp2 -f mpeg".into(),
            [Mpeg1Video, Mp3],
        ),
        (
            "mpeg2.vob",
            "-c:v mpeg2video -b:v 1M -bf 2 -c:a mp2".into(),
            [Mpeg2Video, Mp3],
        ),
        (
            "ac3.vob",
            "-c:v mpeg2video -b:v 3M -bf 2 -c:a ac3 -ac 6".into(),
            [Mpeg2Video, Ac3],
        ),
        (
            "dts.vob",
            "-c:v mpeg2video -b:v 3M -bf 2 -c:a dca -strict -2 -ac 6".into(),
            [Mpeg2Video, Dts],
        ),
        (
            "pcm.vob",
            "-c:v mpeg2video -b:v 3M -bf 2 -c:a pcm_dvd".into(),
            [Mpeg2Video, Pcm],
        ),
        ("vcd.mpg", "-target pal-vcd".into(), [Mpeg1Video, Mp3]),
        (
            "svcd.mpg",
            "-target pal-svcd -s 352x288".into(),
            [Mpeg2Video, Mp3],
        ),
        (
            "dvd.mpg",
            "-target pal-dvd -s 352x288".into(),
            [Mpeg2Video, Ac3],
        ),
        (
            "ntsc.mpg",
            "-target ntsc-dvd -s 352x288".into(),
            [Mpeg2Video, Ac3],
        ),
        (
            "fields.vob",
            "-c:v mpeg2video -b:v 1M -bf 2 -flags +ildct+ilme -c:a mp2".into(),
            [Mpeg2Video, Mp3],
        ),
        ("h264.vob", sound("-c:a mp2"), [H264, Mp3]),
        ("h264_ac3.vob", sound("-c:a ac3"), [H264, Ac3]),
        (
            "mpeg4.vob",
            "-c:v mpeg4 -b:v 1M -bf 2 -c:a libmp3lame".into(),
            [Mpeg4Video, Mp3],
        ),
    ] {
        compare(name, &options, &codecs);
    }
    for (name, options, codec) in [
        (
            "mpeg1.m2v",
            "-map 0:v -c:v mpeg1video -f mpeg1video",
            Mpeg1Video,
        ),
        ("mpeg2.m2v", "-map 0:v -c:v mpeg2video -bf 2", Mpeg2Video),
        (
            "open.m2v",
            "-map 0:v -c:v mpeg2video -bf 2 -flags +ildct+ilme -r 30000/1001",
            Mpeg2Video,
        ),
    ] {
        compare(name, options, &[codec]);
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

/// Joined recordings, each with times from the start, have to go on.
#[test]
#[ignore = "needs FFmpeg"]
fn joined_recordings() {
    let options = "-c:v mpeg2video -b:v 6M -minrate 6M -g 12 -bf 2 -c:a ac3 -f vob";
    let long = make("joined.vob", 40, options).0;
    let short = make("joined.vob", 2, options).0;
    let parts = [&short, &long, &short, &short, &long];
    let data = parts.map(|part| &part[..]).concat();
    // Larger than what is searched completely.
    assert!(data.len() > 20 << 20, "{}", data.len());
    let mut reader = open(data);
    let expected = 86_000_000_000;
    let duration = reader.duration().unwrap();
    assert!((duration - expected).abs() < 100_000_000, "{duration}");
    let all = packets(&mut reader);
    assert_eq!(reader.duration(), Some(duration));
    let mut times: Vec<_> = all.iter().filter(|p| p.track == 0).collect();
    assert_eq!(times.len(), 86 * 25);
    times.sort_by_key(|packet| packet.time);
    for (number, packet) in (0..).zip(times) {
        let expected = number * 40_000_000;
        let time = packet.time.unwrap();
        assert!((time - expected).abs() < 60_000_000, "{time} {expected}");
    }
    seek_everywhere("joined.vob", &mut reader, &all, 86_000);
}

/// Sound of DVDs has to be decoded to the same too.
#[test]
#[ignore = "needs FFmpeg"]
fn dvd_sound_matches_ffmpeg() {
    for (channels, rate, codec, bits) in [
        (1, 96000, "s24be", 24),
        (2, 48000, "s16be", 16),
        (2, 48000, "s24be", 24),
        (6, 48000, "s16be", 16),
        (6, 48000, "s24be", 24),
    ] {
        let path = path(&format!("{channels}-{bits}.vob"));
        let sines: Vec<_> = (1..=channels).map(|n| format!("sin({n}000*t)/2")).collect();
        let format = if bits == 16 { "s16" } else { "s32" };
        let options = format!(
            "-y -f lavfi -i aevalsrc={}:s={rate}:d=1 -c:a pcm_dvd -sample_fmt {format}",
            sines.join("|")
        );
        run("ffmpeg", &options, &path);
        let mut reader = open(std::fs::read(&path).unwrap());
        let info = reader.tracks()[0].audio().unwrap().clone();
        assert_eq!((info.channels, info.sample_rate), (channels, rate));
        assert_eq!(info.pcm.unwrap().bits, bits);
        let packets = packets(&mut reader).into_iter();
        let ours: Vec<u8> = packets.flat_map(|p| p.data).collect();
        let mut command = Command::new("ffmpeg");
        command.args(["-v", "error", "-i"]).arg(&path);
        let theirs = command.args(["-f", codec, "-"]).output().unwrap().stdout;
        assert!(!ours.is_empty() && ours == theirs, "{channels} {bits}");
        std::fs::remove_file(&path).unwrap();
    }
}

/// Seeks in a longer file, and compares with all packets.
#[test]
#[ignore = "needs FFmpeg"]
fn seeking_in_a_long_file() {
    let mpeg2 = "-c:v mpeg2video -b:v 4M -minrate 4M -g 100 -bf 2";
    for (name, options) in [
        ("long.ts", format!("{X264} -b:v 4M -g 100 -c:a ac3")),
        (
            "long.m2ts",
            format!("{X264} -b:v 4M -g 100 -c:a ac3 -mpegts_m2ts_mode 1"),
        ),
        ("long.vob", format!("{mpeg2} -c:a ac3")),
        ("long.mpg", format!("{mpeg2} -c:a mp2 -f mpeg")),
        ("long.m2v", format!("{mpeg2} -map 0:v")),
        ("long.wmv", "-c:v wmv2 -b:v 4M -g 100 -c:a wmav2".to_owned()),
        ("long.flv", format!("{X264} -b:v 4M -g 100 {AAC}")),
    ] {
        let (data, _, _) = make(name, 120, &options);
        let mut reader = open(data);
        let duration = reader.duration().unwrap();
        assert!(
            (duration - 120_000_000_000).abs() < 100_000_000,
            "{duration}"
        );
        let all = packets(&mut reader);
        seek_everywhere(name, &mut reader, &all, 120_000);
    }
}

/// Compares with all packets after seeking to many times, up to one in
/// milliseconds.
fn seek_everywhere(name: &str, reader: &mut Opened, all: &[Packet], end: i64) {
    let tracks = [&[0, 1][..], &[1]];
    for tracks in &tracks[..reader.tracks().len().min(2)] {
        reader.select(tracks);
        let times = (-1000..end + 3000).step_by(1370);
        for time in times.map(|time| time * 1_000_000) {
            reader.seek(time).unwrap();
            let lead = |p: &&Packet| p.track == tracks[0] && p.is_key;
            let first = std::iter::from_fn(|| reader.next_packet().unwrap());
            let first = first.take(200).find(|p| lead(&p)).unwrap();
            let mut keys = all.iter().filter(lead);
            let start = keys.clone().next().unwrap();
            let best = keys.rfind(|key| key.time.unwrap() <= time).unwrap_or(start);
            assert_eq!(first.offset, best.offset, "{name} {time}");
            if tracks[0] == 0 {
                assert_eq!(first.time, best.time, "{name} {time}");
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
        ("wmv1.avi", "-c:v wmv1 -g 25 -c:a wmav2", [Wmv1, Wma2]),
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

/// Compares an FLV file with what ffprobe reads.
fn compare_flv(name: &str, options: &str, codecs: &[Codec]) {
    let (data, list, _) = make(name, 4, options);
    let mut reader = open(data);
    assert_eq!(reader.format(), Format::Flv, "{name}");
    let duration = reader.duration().unwrap();
    assert!(
        (duration - 4_000_000_000).abs() < 100_000_000,
        "{name}: {duration}"
    );
    let packets = packets(&mut reader);
    let theirs: Vec<Vec<&str>> = list.lines().map(|line| line.split(',').collect()).collect();
    // The first time in the file counts as 0.
    let time = |fields: &[&str]| fields[1].parse::<i64>().unwrap();
    let first = theirs.iter().map(|fields| time(fields)).min().unwrap();
    let mut found = Vec::new();
    for (index, track) in reader.tracks().iter().enumerate() {
        found.push(track.codec());
        if let Some(info) = track.video() {
            assert_eq!((info.width, info.height), (352, 288), "{name}");
        }
        let ours: Vec<_> = packets.iter().filter(|p| p.track == index).collect();
        // The order of the tracks can be different.
        let is_video = track.kind() == TrackKind::Video;
        let is_same = |fields: &&Vec<&str>| {
            let mut all = theirs.iter().filter(|other| other[0] == fields[0]);
            all.all(|other| other[4].starts_with('K')) != is_video
        };
        let theirs: Vec<_> = theirs.iter().filter(is_same).collect();
        println!("{name}: {:?}, {} packets", track.codec(), ours.len());
        assert_eq!(ours.len(), theirs.len(), "{name}: track {index}");
        for (packet, fields) in ours.iter().zip(theirs) {
            let same = |time: Option<i64>, expected: &str| {
                time.unwrap() / 1_000_000 + first == expected.parse::<i64>().unwrap()
            };
            assert!(same(packet.time, fields[1]), "{name}: {fields:?}");
            let decode_time = packet.decode_time.or(packet.time);
            assert!(same(decode_time, fields[2]), "{name}: {fields:?}");
            assert_eq!(packet.data.len().to_string(), fields[3], "{name}");
            assert_eq!(packet.is_key, fields[4].starts_with('K'), "{name}");
            assert!(!packet.is_damaged, "{name}");
            let data = match track.codec() {
                Codec::H264 | Codec::Hevc => with_sizes(&packet.data),
                _ => packet.data.clone(),
            };
            let hash = format!("CRC32:{:08x}", crc32(&data));
            assert_eq!(hash, fields[5], "{name}: {fields:?}");
        }
    }
    found.sort_by_key(|codec| codecs.iter().position(|other| other == codec));
    assert_eq!(found, codecs, "{name}");
}

#[test]
#[ignore = "needs FFmpeg"]
fn flv_matches_ffmpeg() {
    use Codec::*;
    let flash = "-c:v flv1 -g 25";
    for (name, options, codecs) in [
        ("h264.flv", format!("{X264} {AAC}"), [H264, Aac]),
        (
            "hevc.flv",
            format!("-c:v libx265 -x265-params log-level=none:keyint=25 {AAC}"),
            [Hevc, Aac],
        ),
        (
            "av1.flv",
            format!("-c:v libaom-av1 -cpu-used 8 -g 25 {AAC}"),
            [Av1, Aac],
        ),
        (
            "vp9.flv",
            format!("-c:v libvpx-vp9 -deadline realtime -g 25 {AAC}"),
            [Vp9, Aac],
        ),
        (
            "flash.flv",
            format!("{flash} -c:a libmp3lame -ar 44100"),
            [SorensonH263, Mp3],
        ),
        (
            "screen.flv",
            "-c:v flashsv -g 25 -c:a pcm_s16le -ar 44100".into(),
            [ScreenVideo, Pcm],
        ),
        (
            "screen2.flv",
            "-c:v flashsv2 -g 25 -c:a adpcm_swf -ar 44100".into(),
            [ScreenVideo2, FlashAdpcm],
        ),
        (
            "nellymoser.flv",
            format!("{flash} -c:a nellymoser -ar 22050 -ac 1"),
            [SorensonH263, Nellymoser],
        ),
        (
            "speex.flv",
            format!("{flash} -c:a libspeex -ar 16000 -ac 1"),
            [SorensonH263, Speex],
        ),
        (
            "alaw.flv",
            format!("{flash} -c:a pcm_alaw -ar 8000 -ac 1"),
            [SorensonH263, ALaw],
        ),
        (
            "mulaw.flv",
            format!("{flash} -c:a pcm_mulaw -ar 8000 -ac 1"),
            [SorensonH263, MuLaw],
        ),
    ] {
        compare_flv(name, &options, &codecs);
    }
}

/// What FFmpeg decodes from the packets has to be the same as from the file.
#[test]
#[ignore = "needs FFmpeg"]
fn flv_decodes_to_the_same() {
    for (name, options, format) in [
        ("decoded.flv", format!("{X264} -an"), "h264"),
        (
            "decoded_hevc.flv",
            "-c:v libx265 -x265-params log-level=none -an".into(),
            "hevc",
        ),
    ] {
        let (data, _, _) = make(name, 4, &options);
        let mut reader = open(data.clone());
        let mut stream = reader.tracks()[0].config().unwrap().to_vec();
        let packets = packets(&mut reader).into_iter();
        stream.extend(packets.flat_map(|packet| packet.data));
        let decode = |data: &[u8], format: &str| {
            let path = path(&format!("decode-{name}"));
            std::fs::write(&path, data).unwrap();
            let input = format!("-f {format} -i {}", path.display());
            let pictures = run(
                "ffmpeg",
                &format!("{input} -fps_mode passthrough -f framemd5"),
                Path::new("-"),
            );
            std::fs::remove_file(&path).unwrap();
            let pictures = pictures.lines().filter(|line| !line.starts_with('#'));
            let hash = |line: &str| line.rsplit(',').next().unwrap().to_owned();
            pictures.map(hash).collect::<Vec<_>>()
        };
        let expected = decode(&data, "flv");
        assert_eq!(expected.len(), 100);
        assert_eq!(decode(&stream, format), expected, "{name}");
    }
}

fn compare_asf(name: &str, options: &str, codecs: &[Codec]) {
    let (data, list, _) = make(name, 4, options);
    let mut reader = open(data);
    assert_eq!(reader.format(), Format::Asf, "{name}");
    let duration = reader.duration().unwrap();
    assert!(
        (duration - 4_000_000_000).abs() < 100_000_000,
        "{name}: {duration}"
    );
    let packets = packets(&mut reader);
    let found: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
    assert_eq!(found, codecs, "{name}");
    let theirs: Vec<Vec<&str>> = list.lines().map(|line| line.split(',').collect()).collect();
    for (index, track) in reader.tracks().iter().enumerate() {
        let ours: Vec<_> = packets.iter().filter(|p| p.track == index).collect();
        let theirs = theirs
            .iter()
            .filter(|fields| fields[0] == index.to_string());
        let theirs: Vec<_> = theirs.collect();
        println!("{name}: {:?}, {} packets", track.codec(), ours.len());
        assert_eq!(ours.len(), theirs.len(), "{name}: track {index}");
        if options.contains("-bf 2") && track.codec() != Codec::H264 && index == 0 {
            // The first picture is decoded at 0 and shown when the next one is.
            let mut times: Vec<_> = ours.iter().map(|packet| packet.time.unwrap()).collect();
            times.sort();
            assert!(
                times.into_iter().eq((1..=100).map(|n| n * 40_000_000)),
                "{name}"
            );
        }
        for (packet, fields) in ours.iter().zip(theirs) {
            // FFmpeg does not find out all times either, and rounds in other ways
            // where frames start inside of a media object.
            let same = |time: Option<i64>, expected: &str| match (time, expected.parse::<i64>()) {
                (Some(time), Ok(expected)) => (time / 1_000_000 - expected).abs() <= 1,
                _ => true,
            };
            // For H.264, only the time of decoding is in the file, and for MPEG-2
            // FFmpeg only guesses.
            if !matches!(track.codec(), Codec::H264 | Codec::Mpeg2Video) {
                assert!(same(packet.time, fields[1]), "{name}: {fields:?}");
            }
            let decode_time = packet.decode_time.or(packet.time);
            assert!(same(decode_time, fields[2]), "{name}: {fields:?}");
            assert_eq!(packet.data.len().to_string(), fields[3], "{name}");
            assert_eq!(packet.is_key, fields[4].starts_with('K'), "{name}");
            assert!(!packet.is_damaged, "{name}");
            let hash = format!("CRC32:{:08x}", crc32(&packet.data));
            let with_sizes = format!("CRC32:{:08x}", crc32(&with_sizes(&packet.data)));
            assert!([hash, with_sizes].contains(&fields[5].to_owned()), "{name}");
        }
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn asf_matches_ffmpeg() {
    use Codec::*;
    for (name, options, codecs) in [
        ("wmv2.wmv", "-c:v wmv2 -g 25 -c:a wmav2", [Wmv2, Wma2]),
        ("wmv1.wmv", "-c:v wmv1 -g 25 -c:a wmav1", [Wmv1, Wma1]),
        (
            "small.wmv",
            "-c:v wmv2 -g 25 -c:a wmav2 -packet_size 500",
            [Wmv2, Wma2],
        ),
        (
            "large.wmv",
            "-c:v wmv2 -g 25 -c:a wmav2 -packet_size 60000",
            [Wmv2, Wma2],
        ),
        (
            "msmpeg4.asf",
            "-c:v msmpeg4 -g 25 -c:a libmp3lame",
            [MsMpeg4V3, Mp3],
        ),
        (
            "mpeg4.asf",
            "-c:v mpeg4 -bf 2 -g 25 -c:a ac3",
            [Mpeg4Video, Ac3],
        ),
        (
            "mpeg2.asf",
            "-c:v mpeg2video -bf 2 -g 25 -c:a mp2",
            [Mpeg2Video, Mp3],
        ),
        (
            "h264.asf",
            "-c:v libx264 -bf 2 -pix_fmt yuv420p -c:a aac",
            [H264, Aac],
        ),
        ("mjpeg.asf", "-c:v mjpeg -c:a pcm_s16le", [Mjpeg, Pcm]),
    ] {
        compare_asf(name, options, &codecs);
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn rm_matches_ffmpeg() {
    use Codec::*;
    for (name, options, codecs) in [
        ("rv10.rm", "-c:v rv10 -g 25 -c:a ac3", [Rv10, Ac3]),
        ("rv20.rm", "-c:v rv20 -g 25 -c:a ac3", [Rv20, Ac3]),
        (
            "large.rm",
            "-c:v rv20 -g 25 -b:v 3M -s 352x288 -c:a ac3 -b:a 384k",
            [Rv20, Ac3],
        ),
        (
            "slow.rm",
            "-c:v rv10 -g 25 -c:a ac3 -ac 1 -ar 32000 -b:a 32k",
            [Rv10, Ac3],
        ),
    ] {
        let (data, list, _) = make(name, 4, options);
        let mut reader = open(data);
        assert_eq!(reader.format(), Format::RealMedia, "{name}");
        let duration = reader.duration().unwrap();
        assert!(
            (duration - 4_000_000_000).abs() < 100_000_000,
            "{name}: {duration}"
        );
        let packets = packets(&mut reader);
        let found: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
        assert_eq!(found, codecs, "{name}");
        let theirs: Vec<Vec<&str>> = list.lines().map(|line| line.split(',').collect()).collect();
        for (index, track) in reader.tracks().iter().enumerate() {
            let ours: Vec<_> = packets.iter().filter(|p| p.track == index).collect();
            let number = index.to_string();
            let theirs: Vec<_> = theirs.iter().filter(|fields| fields[0] == number).collect();
            println!("{name}: {:?}, {} packets", track.codec(), ours.len());
            assert_eq!(ours.len(), theirs.len(), "{name}: track {index}");
            for (packet, fields) in ours.iter().zip(theirs) {
                let time = packet.time.unwrap() / 1_000_000;
                let expected: i64 = fields[1].parse().unwrap();
                assert!((time - expected).abs() <= 1, "{name}: {time} {fields:?}");
                assert_eq!(packet.data.len().to_string(), fields[3], "{name}");
                assert_eq!(packet.is_key, fields[4].starts_with('K'), "{name}");
                assert!(!packet.is_damaged, "{name}");
                let hash = format!("CRC32:{:08x}", crc32(&packet.data));
                assert_eq!(hash, fields[5], "{name}");
            }
        }
    }
}

fn compare_ogg(name: &str, options: &str, codecs: &[Codec]) {
    let (data, list, _) = make(name, 4, options);
    let mut reader = open(data);
    assert_eq!(reader.format(), Format::Ogg, "{name}");
    let duration = reader.duration().unwrap();
    assert!(
        (duration - 4_000_000_000).abs() < 50_000_000,
        "{name}: {duration}"
    );
    let packets = packets(&mut reader);
    let found: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
    assert_eq!(found, codecs, "{name}");
    let theirs: Vec<Vec<&str>> = list.lines().map(|line| line.split(',').collect()).collect();
    for (index, track) in reader.tracks().iter().enumerate() {
        let ours: Vec<_> = packets.iter().filter(|p| p.track == index).collect();
        let theirs = theirs
            .iter()
            .filter(|fields| fields[0] == index.to_string());
        let theirs: Vec<_> = theirs.collect();
        println!("{name}: {:?}, {} packets", track.codec(), ours.len());
        assert_eq!(ours.len(), theirs.len(), "{name}: track {index}");
        let rate = match track.codec() {
            Codec::Theora | Codec::Vp8 => 25,
            // Its times always count in 48000 Hz.
            Codec::Opus => 48000,
            _ => track.audio().unwrap().sample_rate,
        };
        for (number, (packet, fields)) in ours.iter().zip(theirs).enumerate() {
            let time = i128::from(packet.time.unwrap()) * i128::from(rate);
            let expected = fields[1].parse::<i128>().unwrap() * 1_000_000_000;
            // The first packet of Vorbis has no sound, but FFmpeg gives it a length.
            if track.codec() != Codec::Vorbis || number > 0 {
                assert!(
                    (time - expected).abs() <= i128::from(rate),
                    "{name}: {fields:?}"
                );
            }
            assert_eq!(packet.data.len().to_string(), fields[3], "{name}");
            assert_eq!(packet.is_key, fields[4].starts_with('K'), "{name}");
            assert!(!packet.is_damaged, "{name}");
            let hash = format!("CRC32:{:08x}", crc32(&packet.data));
            assert_eq!(hash, fields[5], "{name}");
        }
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn ogg_matches_ffmpeg() {
    use Codec::*;
    for (name, options, codecs) in [
        (
            "theora.ogv",
            "-c:v libtheora -g 25 -c:a libvorbis",
            &[Theora, Vorbis][..],
        ),
        (
            "vp8.ogv",
            "-c:v libvpx -deadline realtime -auto-alt-ref 1 -g 25 -c:a libopus",
            &[Vp8, Opus],
        ),
        (
            "short.ogv",
            "-c:v libtheora -g 5 -page_duration 1 -c:a libopus -frame_duration 2.5",
            &[Theora, Opus],
        ),
        (
            "long.ogv",
            "-c:v libtheora -g 500 -page_duration 1500000 -c:a libspeex -ar 16000 -ac 1",
            &[Theora, Speex],
        ),
        ("flac.ogg", "-vn -c:a flac", &[Flac]),
        ("low.ogg", "-vn -c:a libvorbis -ar 8000", &[Vorbis]),
    ] {
        compare_ogg(name, options, codecs);
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn wtv_matches_ffmpeg() {
    use Codec::*;
    for (name, options, codecs) in [
        (
            "mpeg2.wtv",
            "-c:v mpeg2video -bf 2 -g 25 -c:a mp2",
            [Mpeg2Video, Mp3],
        ),
        (
            "large.wtv",
            "-c:v mpeg2video -bf 2 -g 25 -b:v 20M -s 720x576 -c:a ac3",
            [Mpeg2Video, Ac3],
        ),
        (
            "h264.wtv",
            "-c:v libx264 -bf 2 -g 25 -pix_fmt yuv420p -c:a ac3",
            [H264, Ac3],
        ),
        (
            "mp3.wtv",
            "-c:v mpeg2video -bf 0 -g 25 -c:a libmp3lame",
            [Mpeg2Video, Mp3],
        ),
    ] {
        let (data, list, _) = make(name, 4, options);
        let mut reader = open(data);
        assert_eq!(reader.format(), Format::Wtv, "{name}");
        let duration = reader.duration().unwrap();
        let expected = 4_000_000_000;
        assert!(
            (duration - expected).abs() < 100_000_000,
            "{name}: {duration}"
        );
        let all = packets(&mut reader);
        let found: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
        assert_eq!(found, codecs, "{name}");
        let theirs: Vec<Vec<&str>> = list.lines().map(|line| line.split(',').collect()).collect();
        let times = theirs.iter().filter_map(|line| line[1].parse::<i64>().ok());
        let start = times.min().unwrap();
        for (index, codec) in codecs.iter().enumerate() {
            let ours: Vec<_> = all.iter().filter(|p| p.track == index).collect();
            let number = index.to_string();
            let theirs: Vec<_> = theirs.iter().filter(|line| line[0] == number).collect();
            println!("{name}: {:?}, {} packets", codec, ours.len());
            assert_eq!(ours.len(), theirs.len(), "{name}: track {index}");
            for (packet, line) in ours.iter().zip(theirs) {
                let expected = (line[1].parse::<i64>().unwrap() - start) * 100;
                let distance = packet.time.unwrap() - expected;
                assert!(distance.abs() <= 1000, "{name}: {distance} {line:?}");
                assert_eq!(packet.is_key, line[4].starts_with('K'), "{name}: {line:?}");
                assert!(!packet.is_damaged, "{name}: {line:?}");
                let hash = format!("CRC32:{:08x}", crc32(&packet.data));
                assert_eq!(hash, line[5], "{name}: {line:?}");
            }
        }
        seek_everywhere(name, &mut reader, &all, 4000);
    }
}

/// DV and GXF, which FFmpeg only makes with the size of TV.
#[test]
#[ignore = "needs FFmpeg"]
fn dv_and_gxf_match_ffmpeg() {
    use Codec::*;
    const PAL: &str = "-s 720x576 -r 25 -ar 48000";
    const NTSC: &str = "-s 720x480 -r 30000/1001 -ar 48000";
    let dv = |size: &str, format: &str| format!("{size} -c:v dvvideo -pix_fmt {format} -ac 2");
    let mpeg = |size: &str| format!("{size} -c:v mpeg2video -b:v 4M -bf 2 -ac 1");
    for (name, options, codec) in [
        ("pal.dv", dv(PAL, "yuv420p"), Dv),
        ("ntsc.dv", dv(NTSC, "yuv411p"), Dv),
        ("pal50.dv", dv(PAL, "yuv422p"), Dv),
        ("ntsc50.dv", dv(NTSC, "yuv422p"), Dv),
        ("pal.gxf", mpeg(PAL), Mpeg2Video),
        ("ntsc.gxf", mpeg(NTSC), Mpeg2Video),
        ("dv.gxf", format!("{} -ac 1", dv(PAL, "yuv420p")), Dv),
    ] {
        let (data, list, _) = make(name, 3, &options);
        let mut reader = open(data);
        assert_eq!(reader.tracks()[0].codec(), codec, "{name}");
        let all = packets(&mut reader);
        for (index, track) in reader.tracks().iter().enumerate() {
            if track.kind() == TrackKind::Other {
                continue;
            }
            let ours = all.iter().filter(|packet| packet.track == index);
            let ours: Vec<_> = ours.collect();
            let theirs = list.lines().map(|line| line.split(',').collect::<Vec<_>>());
            let theirs: Vec<_> = theirs.filter(|line| line[0] == index.to_string()).collect();
            assert_eq!(ours.len(), theirs.len(), "{name}: track {index}");
            for (packet, line) in ours.iter().zip(theirs) {
                let hash = format!("CRC32:{:08x}", crc32(&packet.data));
                assert_eq!(hash, line[line.len() - 1], "{name}: {line:?}");
                assert!(!packet.is_damaged && packet.time.is_some(), "{name}");
            }
            println!("{name}: {:?}, {} packets", track.codec(), ours.len());
        }
        seek_everywhere(name, &mut reader, &all, 3000);
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn mxf_matches_ffmpeg() {
    use Codec::*;
    const PAL: &str = "-s 720x576 -r 25 -ar 48000";
    const HD: &str = "-s 1920x1080 -r 25 -ar 48000";
    let imx = "-c:v mpeg2video -g 1 -b:v 50M -minrate 50M -maxrate 50M -bufsize 2M \
               -pix_fmt yuv422p -intra_vlc 1 -non_linear_quant 1 -flags +ildct+low_delay \
               -rc_init_occupancy 2M -ps 1 -qmin 1 -qmax 3 -dc 10 -ac 2";
    let atom = "-map 0:v -c:v dnxhd -b:v 120M -pix_fmt yuv422p -f mxf_opatom";
    for (name, options, codecs) in [
        (
            "mpeg2.mxf",
            format!("{HD} -c:v mpeg2video -b:v 20M -bf 2 -g 12 -c:a pcm_s24le -ac 2"),
            &[Mpeg2Video, Pcm][..],
        ),
        (
            "h264.mxf",
            "-c:v libx264 -preset fast -bf 3 -c:a pcm_s16le -ac 1".into(),
            &[H264, Pcm],
        ),
        (
            "intra.mxf",
            format!("{HD} -c:v libx264 -pix_fmt yuv422p10 -avcintra-class 100"),
            &[H264, Pcm],
        ),
        (
            "prores.mxf",
            "-c:v prores_ks -profile:v 2".into(),
            &[ProRes, Pcm],
        ),
        (
            "dnxhd.mxf",
            "-c:v dnxhd -profile:v dnxhr_sq -pix_fmt yuv422p".into(),
            &[DnxHd, Pcm],
        ),
        ("jpeg2000.mxf", "-c:v jpeg2000".into(), &[Jpeg2000, Pcm]),
        (
            "dv.mxf",
            format!("{PAL} -c:v dvvideo -pix_fmt yuv420p"),
            &[Dv, Pcm],
        ),
        ("ffv1.mxf", "-c:v ffv1 -level 3".into(), &[Ffv1, Pcm]),
        (
            "imx.mxf",
            format!("{PAL} {imx} -f mxf_d10"),
            &[Mpeg2Video, Pcm],
        ),
        ("atom.mxf", format!("{HD} {atom}"), &[DnxHd]),
        (
            "sound.mxf",
            "-vn -c:a pcm_s16le -ac 1 -ar 48000 -f mxf_opatom".into(),
            &[Pcm],
        ),
    ] {
        let (data, list, _) = make(name, 3, &options);
        let mut reader = open(data);
        assert_eq!(reader.format(), Format::Mxf, "{name}");
        let found: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
        assert_eq!(found, codecs, "{name}");
        let duration = reader.duration().unwrap();
        assert!(
            (duration - 3_000_000_000).abs() < 50_000_000,
            "{name}: {duration}"
        );
        let all = packets(&mut reader);
        for (index, track) in reader.tracks().iter().enumerate() {
            let ours: Vec<_> = all.iter().filter(|packet| packet.track == index).collect();
            println!("{name}: {:?}, {} packets", track.codec(), ours.len());
            let theirs = list.lines().map(|line| line.split(',').collect::<Vec<_>>());
            let theirs: Vec<_> = theirs.filter(|line| line[0] == index.to_string()).collect();
            // Sound without pictures can be divided anywhere.
            if codecs == [Pcm] {
                let count = |fields: &Vec<&str>| fields[3].parse::<usize>().unwrap();
                let size: usize = ours.iter().map(|packet| packet.data.len()).sum();
                assert_eq!(size, theirs.iter().map(count).sum::<usize>(), "{name}");
                continue;
            }
            assert_eq!(ours.len(), theirs.len(), "{name}: track {index}");
            let rate = track.audio().map_or(25, |audio| audio.sample_rate);
            for (packet, fields) in ours.iter().zip(theirs) {
                if let Ok(expected) = fields[1].parse::<i64>() {
                    // FFmpeg does not write when H.264 with B-frames is shown.
                    let time = packet.time.or(packet.decode_time).unwrap();
                    let time = time * i64::from(rate) / 1_000_000_000;
                    assert!((time - expected).abs() <= 1, "{name}: {fields:?}");
                }
                // FFmpeg says that FFV1 has no keys at all.
                if track.codec() != Ffv1 {
                    assert_eq!(packet.is_key, fields[4].starts_with('K'), "{name}");
                }
                assert!(!packet.is_damaged, "{name}");
                let hash = format!("CRC32:{:08x}", crc32(&packet.data));
                assert_eq!(hash, fields[5], "{name}: {fields:?}");
            }
        }
        seek_everywhere(name, &mut reader, &all, 3000);
    }
}

/// Compares a NUT or Y4M file with what ffprobe reads.
fn compare_raw(name: &str, options: &str, codecs: &[Codec]) {
    let (data, list, _) = make(name, 4, options);
    let mut reader = open(data);
    let is_nut = name.ends_with(".nut");
    let format = if is_nut { Format::Nut } else { Format::Y4m };
    assert_eq!(reader.format(), format, "{name}");
    let duration = reader.duration().unwrap();
    assert!(
        (duration - 4_000_000_000).abs() < 100_000_000,
        "{name}: {duration}"
    );
    let packets = packets(&mut reader);
    let found: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
    assert_eq!(found, codecs, "{name}");
    let theirs = list
        .lines()
        .map(|line| line.split(',').collect::<Vec<_>>())
        // FFmpeg writes an empty one after the end of FLAC.
        .filter(|fields| fields[3] != "0");
    let theirs: Vec<_> = theirs.collect();
    // In nanoseconds. The first time in the file counts as 0.
    let time = |fields: &[&str]| {
        let track = &reader.tracks()[fields[0].parse::<usize>().unwrap()];
        let rate = match track.audio() {
            Some(audio) => audio.sample_rate,
            None if is_nut => 51200,
            None => 25,
        };
        fields[1].parse::<i128>().unwrap() * 1_000_000_000 / i128::from(rate)
    };
    let first = theirs.iter().map(|fields| time(fields)).min().unwrap();
    for (index, track) in reader.tracks().iter().enumerate() {
        if let Some(info) = track.video() {
            assert_eq!((info.width, info.height), (352, 288), "{name}");
        }
        let ours: Vec<_> = packets.iter().filter(|p| p.track == index).collect();
        let theirs = theirs
            .iter()
            .filter(|fields| fields[0] == index.to_string());
        let theirs: Vec<_> = theirs.collect();
        println!("{name}: {:?}, {} packets", track.codec(), ours.len());
        assert_eq!(ours.len(), theirs.len(), "{name}: track {index}");
        for (packet, fields) in ours.iter().zip(theirs) {
            let difference = i128::from(packet.time.unwrap()) + first - time(fields);
            assert!(difference.abs() <= 2, "{name}: {fields:?} {difference}");
            assert_eq!(packet.is_key, fields[4].starts_with('K'), "{name}");
            assert!(!packet.is_damaged, "{name}");
            assert_eq!(packet.data.len().to_string(), fields[3], "{name}");
            let hash = format!("CRC32:{:08x}", crc32(&packet.data));
            assert_eq!(hash, fields[5], "{name}: {fields:?}");
        }
    }
    if reader.tracks()[0].kind() == TrackKind::Video {
        seek_everywhere(name, &mut reader, &packets, 4000);
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn nut_matches_ffmpeg() {
    use Codec::*;
    let h264 = format!("{X264} {AAC}");
    let pipe = format!("{h264} -syncpoints none -strict -2");
    let late = format!("{h264} -output_ts_offset 1000");
    for (name, options, codecs) in [
        ("h264.nut", h264.as_str(), &[H264, Aac][..]),
        ("pipe.nut", &pipe, &[H264, Aac]),
        ("late.nut", &late, &[H264, Aac]),
        (
            "hevc.nut",
            "-c:v libx265 -preset ultrafast -x265-params log-level=error -c:a libopus",
            &[Hevc, Opus],
        ),
        (
            "mpeg4.nut",
            "-c:v mpeg4 -g 25 -bf 2 -c:a libmp3lame",
            &[Mpeg4Video, Mp3],
        ),
        (
            "mpeg2.nut",
            "-c:v mpeg2video -g 15 -bf 2 -c:a mp2 -write_index 0",
            &[Mpeg2Video, Mp3],
        ),
        ("mpeg1.nut", "-c:v mpeg1video -c:a ac3", &[Mpeg1Video, Ac3]),
        (
            "theora.nut",
            "-c:v libtheora -c:a libvorbis",
            &[Theora, Vorbis],
        ),
        ("ffv1.nut", "-c:v ffv1 -c:a flac", &[Ffv1, Flac]),
        (
            "vp9.nut",
            "-c:v libvpx-vp9 -deadline realtime -cpu-used 8 -c:a pcm_s24be",
            &[Vp9, Pcm],
        ),
        (
            "raw.nut",
            "-c:v rawvideo -pix_fmt yuv422p10 -t 4 -c:a pcm_s16le",
            &[Uncompressed, Pcm],
        ),
        (
            "mjpeg.nut",
            "-c:v mjpeg -pix_fmt yuvj420p -c:a pcm_alaw",
            &[Mjpeg, ALaw],
        ),
    ] {
        compare_raw(name, options, codecs);
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn y4m_matches_ffmpeg() {
    for layout in [
        "yuv420p",
        "yuv411p",
        "yuv422p",
        "yuv444p",
        "yuva444p",
        "gray",
        "gray10",
        "gray16",
        "yuv420p9",
        "yuv422p10",
        "yuv444p12",
        "yuv420p14",
        "yuv444p16",
    ] {
        let options = format!("-map 0:v -strict -1 -pix_fmt {layout}");
        compare_raw(&format!("{layout}.y4m"), &options, &[Codec::Uncompressed]);
    }
}
