//! Hardware check: does InstantDictate hear the mic in exclusive mode while others do not?
//! `cargo run --release --example micprobe -- [device-id]`
#[allow(dead_code)]
#[path = "../src/audio_capture.rs"]
mod audio_capture;

#[cfg(windows)]
fn main() {
    use audio_capture::{Level, Recorder, SAMPLE_RATE};
    use std::{thread::sleep, time::Duration};
    let dev = std::env::args().nth(1).unwrap_or_default();
    let start = |exclusive| Recorder::start(dev.clone(), exclusive, Level::default(), |_| println!("  notice: mic failed")).unwrap();
    let report = |name: &str, pcm: Vec<f32>| {
        let nonzero = pcm.iter().filter(|s| **s != 0.0).count();
        let peak = pcm.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        println!("{name}: {:.2}s audio, nonzero {nonzero}, peak {peak:.5}", pcm.len() as f32 / SAMPLE_RATE as f32);
    };
    let other = start(false);
    sleep(Duration::from_secs(1));
    let ours = start(true);
    sleep(Duration::from_secs(1));
    let late = start(false);
    sleep(Duration::from_secs(2));
    report("other app (opened before, expect ~1s)", other.finish());
    report("other app (opened during, expect 0s)", late.finish());
    report("instantdictate exclusive (expect ~3s)", ours.finish());
}

#[cfg(not(windows))]
fn main() {}
