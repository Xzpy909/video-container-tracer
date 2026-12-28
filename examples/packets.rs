//! Lists the tracks and packets of a file.
//!
//! ```sh
//! cargo run --release --example packets -- clip.ts
//! ```
//!
//! With a time in seconds as a second argument, it starts there. With `-q`
//! instead, it only counts the packets.

use std::error::Error;
use std::fs::File;

use video_container_tracer::Reader;

fn seconds(time: Option<i64>) -> String {
    time.map_or("?".into(), |time| format!("{:.6}", time as f64 / 1e9))
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("give a file")?;
    let option = args.next();
    let is_quiet = option.as_deref() == Some("-q");
    let mut reader = Reader::open(File::open(path)?)?;
    println!(
        "{:?}, duration {}",
        reader.format(),
        seconds(reader.duration())
    );
    for program in reader.programs() {
        let name = program.name.as_deref().unwrap_or("without a name");
        println!("program {}: {name}", program.number);
    }
    for (index, track) in reader.tracks().iter().enumerate() {
        print!("track {index}: {:?}, ID {}", track.codec(), track.id());
        if let Some(name) = track.name() {
            print!(", {name}");
        }
        if let Some(language) = track.language() {
            print!(", {language}");
        }
        if let Some(video) = track.video() {
            print!(", {}x{}", video.width, video.height);
        }
        if let Some(audio) = track.audio() {
            print!(", {} Hz, {} channels", audio.sample_rate, audio.channels);
        }
        println!(
            "{}",
            if track.is_encrypted() {
                ", encrypted"
            } else {
                ""
            }
        );
    }
    if let Some(start) = option.filter(|_| !is_quiet) {
        reader.seek((start.parse::<f64>()? * 1e9) as i64)?;
    }
    let mut count = 0;
    let mut size = 0;
    while let Some(packet) = reader.next_packet()? {
        count += 1;
        size += packet.data.len();
        if !is_quiet {
            println!(
                "{} {} {} {}{}{}",
                packet.track,
                seconds(packet.time),
                seconds(packet.duration),
                packet.data.len(),
                if packet.is_key { " key" } else { "" },
                if packet.is_damaged { " damaged" } else { "" },
            );
        }
    }
    println!("{count} packets, {size} bytes");
    Ok(())
}
