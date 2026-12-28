# video-container-tracer

Reads video containers, in safe Rust with no dependencies. It finds the video,
sound and subtitle tracks of a file and gives their contents to a decoder. It
does not decode anything itself, and it does not write files.

It is for the formats that [mkv-tracer](https://github.com/Xzpy909/mkv-tracer) and
[mp4-tracer](https://github.com/Xzpy909/mp4-tracer) do not read. So far these are
MPEG transport streams. It is written from the public specifications: ISO/IEC
13818-1 (ITU-T H.222.0), ETSI EN 300 468, and those of the codecs.

## What works

| | |
|---|---|
| Files | MPEG-TS (`.ts`), also with error correction (204 and 208 bytes), and M2TS from Blu-ray discs and AVCHD cameras (`.m2ts`, `.mts`) |
| Video | H.264, HEVC, VVC, MPEG-1, MPEG-2, MPEG-4 Part 2, VC-1 |
| Sound | AAC (ADTS and LATM), MP1, MP2, MP3, AC-3, E-AC-3, DTS and DTS-HD, TrueHD, Opus, uncompressed audio of Blu-ray discs |
| Subtitles | PGS, DVB subtitles, teletext, with languages and pages |
| Other codecs | The contents as they are in the file, one PES packet at a time |
| Times | Presentation and decoding times from the start of the file, also when the clock of the file starts again from 0 |
| Seeking | To the last key packet before a time |
| Also | Several programs and their names, size and pixel aspect of video, channels and sample rate of sound, tracks that appear later |

A transport stream does not tell where pictures and frames of sound start and
end. This library finds out, so that each packet is one picture, or one frame of
sound. Two fields in H.264 or MPEG-2 make one picture.

Recordings often have damaged parts. Reading goes on after them, and packets that
lack something are marked with `Packet::is_damaged`.

What is left out:

- Encrypted parts, and Blu-ray discs that are still encrypted
- Chapters, titles and the order of files of a Blu-ray disc, which are in other
  files next to the `.m2ts` files
- Joined recordings where the times start again: the packets are all there, but
  their times jump, and the duration and seeking can be wrong
- Times after more than 23 hours

So far everything was tested with files made by FFmpeg or by hand, and not with
real discs or broadcasts. PGS, DTS-HD, AC-3 inside TrueHD, and the languages and
pages of DVB subtitles and teletext were only tested with small streams made by
hand. VVC, VC-1, MP1 and 3D video (MVC) were not tested at all.

## Use

```rust
use std::fs::File;
use video_container_tracer::{Reader, TrackKind};

let mut reader = Reader::open(File::open("clip.m2ts")?)?;
let mut tracks = reader.tracks().iter();
let video = tracks.position(|track| track.kind() == TrackKind::Video).unwrap();

reader.select(&[video]);
reader.seek(10_000_000_000)?;
while let Some(packet) = reader.next_packet()? {
    // `packet.data` is one picture, and `packet.time` is when to show it, in
    // nanoseconds. After a seek, the first ones can be earlier than that time.
}
```

`Format::detect` tells from the first 2 KB whether this library can read a file.

Unlike in MP4 and Matroska, H.264 and HEVC have start codes here, and the
parameter sets are in the packets. For
[r264-tracer](https://github.com/Xzpy909/r264-tracer), divide them into NAL units:

```rust
decoder.set_timestamp(packet.time);
for unit in r264_tracer::nal::annex_b_units(&packet.data) {
    decoder.decode_nal(unit)?;
}
```

AAC has an ADTS header before each frame, which `AdtsReader` of
[aac-tracer](https://github.com/Xzpy909/aac-tracer) reads.

To see what is in a file:

```sh
cargo run --release --example packets -- clip.ts
```

## Plan

1. **MPEG-TS and M2TS** (done)
2. **AVI and MPEG-PS:** also OpenDML and DivX; `.mpg`, `.vob`, `.vro`, Video CD
   and raw MPEG video
3. **FLV and WMV:** also F4V and ASF
4. **Older web formats:** RealMedia, Ogg video
5. **Cameras and studios:** MXF, GXF, LXF, raw DV
6. **TV recordings:** WTV, DVR-MS, TiVo, Topfield, PVA
7. **Raw video:** NUT, Y4M
8. **Games and history:** Bink, Smacker, CRI, PSP, NSV, VIVO, FLIC, Amiga ANIM

`Reader`, `Track` and `Packet` are the same for all formats. What is special about
a format is in a folder of its own, such as `src/ts`. `src/frames` divides streams
into pictures and frames of sound, and `src/pes.rs` reads PES packets. MPEG-PS
needs both of these too.

## Tests

`cargo test` needs nothing but Rust. The clips in `tests/data` were made with
`tests/data/generate.sh` from synthetic pictures and sound, and are compared with
what FFmpeg reads from them. `tests/structure.rs` builds streams by hand for what
FFmpeg does not write.

Larger tests run on request. This one makes 25 files with FFmpeg, with many codecs
and layouts, and compares every packet. It also seeks in longer files:

```sh
cargo test --release --test ffmpeg_sweep -- --ignored
```

And this reads a million damaged files with overflow checks on:

```sh
cargo test --profile fuzz --test fuzz -- --ignored --nocapture
```

## License

Either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.
