//! Alarm tones: small synthesized chimes, written as WAV files under the
//! cache and played through the session's audio server.
//!
//! Denial's ringtone setting names its tones but ships no files, so Clock
//! makes its own from the same short names.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

/// The choices, in the order the editor shows them.
pub const SOUNDS: [&str; 5] = ["Denial", "Glass", "Pulse", "Morning", "Silent"];

/// Plays `name` once on every connected output, at `volume` percent of each
/// output's own volume, if it is not Silent and a player and audio server exist.
///
/// An alarm is not a normal sound: it should wake you through the phone's
/// speaker even when earbuds are connected, so it goes to all sinks at once
/// instead of the default one.
pub fn play(name: &str, volume: u8) {
    if name == "Silent" || volume == 0 {
        return;
    }
    let Some(path) = cache_file(name) else {
        return;
    };
    if !path.exists() && std::fs::write(&path, wav(name)).is_err() {
        return;
    }
    let sinks = sinks();
    if sinks.is_empty() {
        play_on(None, volume, &path);
    } else {
        for sink in sinks {
            play_on(Some(&sink), volume, &path);
        }
    }
}

/// Buzzes the phone, the alarm's other half: two pulses. The haptics
/// service is system-wide and the command keeps its connection until the
/// pattern ends.
pub fn vibrate() {
    if std::env::var_os("SEREIN_NO_HAPTICS").is_some() {
        return;
    }
    let _ = Command::new("hapticctl")
        .args(["pattern", "300:0.6,180:0,300:0.6"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// Outputs raised for the ringing alarm, and what they were before.
static HELD: OnceLock<Mutex<Vec<(String, u32, bool)>>> = OnceLock::new();

/// The held outputs, left in the runtime directory so a crash cannot leave
/// the phone muted or blasting.
#[derive(serde::Deserialize, serde::Serialize)]
struct HeldFile {
    pid: u32,
    sinks: Vec<(String, u32, bool)>,
}

fn held_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .map(|dir| dir.join("clockwork-held.json"))
}

fn write_held(sinks: &[(String, u32, bool)]) {
    if let Some(path) = held_path()
        && let Ok(bytes) = serde_json::to_vec(&HeldFile {
            pid: std::process::id(),
            sinks: sinks.to_vec(),
        })
    {
        let _ = std::fs::write(path, bytes);
    }
}

/// Puts back outputs a previous run raised and never released, as after a
/// crash or a kill. A hold whose process still runs is left alone.
pub fn recover() {
    let Some(path) = held_path() else {
        return;
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return;
    };
    let Ok(file) = serde_json::from_slice::<HeldFile>(&bytes) else {
        let _ = std::fs::remove_file(path);
        return;
    };
    let running = std::fs::read_to_string(format!("/proc/{}/comm", file.pid))
        .is_ok_and(|name| name.trim() == "clock");
    if running {
        return;
    }
    for (sink, level, muted) in file.sinks {
        set_sink(&sink, level, muted);
    }
    let _ = std::fs::remove_file(path);
}

fn held() -> &'static Mutex<Vec<(String, u32, bool)>> {
    HELD.get_or_init(|| Mutex::new(Vec::new()))
}

/// Raises every output to the alarm's volume and keeps it there across the
/// repeating tones, until [`release`]. Calling it while held changes nothing,
/// so each tone can call it.
pub fn hold(volume: u8) {
    let mut held = held().lock().unwrap();
    if !held.is_empty() {
        return;
    }
    for sink in sinks_or_default() {
        let Some((level, muted)) = sink_state(&sink) else {
            continue;
        };
        let target = (u32::from(volume.min(100)) * 65536 / 100).max(level);
        if level < target || muted {
            set_sink(&sink, target, false);
            held.push((sink, level, muted));
        }
    }
    write_held(&held);
}

/// Puts the outputs back as they were before the alarm.
pub fn release() {
    let mut held = held().lock().unwrap();
    if held.is_empty() {
        return;
    }
    for (sink, level, muted) in held.drain(..) {
        set_sink(&sink, level, muted);
    }
    if let Some(path) = held_path() {
        let _ = std::fs::remove_file(path);
    }
}

fn sinks_or_default() -> Vec<String> {
    let sinks = sinks();
    if sinks.is_empty() {
        vec!["@DEFAULT_SINK@".to_owned()]
    } else {
        sinks
    }
}

/// Every sink the audio server has, by name: the speaker, Bluetooth, HDMI.
fn sinks() -> Vec<String> {
    let Ok(output) = Command::new("pactl")
        .args(["list", "short", "sinks"])
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1).map(str::to_owned))
        .collect()
}

fn play_on(sink: Option<&str>, volume: u8, path: &std::path::Path) {
    let device = sink.unwrap_or("@DEFAULT_SINK@");
    // paplay takes a sink and a linear stream volume (0 to 65536).
    let mut paplay = Command::new("paplay");
    paplay
        .arg(format!(
            "--volume={}",
            u32::from(volume.min(100)) * 65536 / 100
        ))
        .arg(format!("--device={device}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if paplay.arg(path).spawn().is_ok() {
        return;
    }
    // Without paplay, one stream on the default target is still an alarm.
    if sink.is_none() {
        let _ = Command::new("pw-play")
            .arg(format!("--volume={}", f32::from(volume.min(100)) / 100.0))
            .arg(path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

/// An output's volume and whether it is muted.
fn sink_state(sink: &str) -> Option<(u32, bool)> {
    let volume = Command::new("pactl")
        .args(["get-sink-volume", sink])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&volume.stdout);
    let level = text
        .split("front-left:")
        .nth(1)?
        .split('/')
        .next()?
        .trim()
        .parse()
        .ok()?;
    let mute = Command::new("pactl")
        .args(["get-sink-mute", sink])
        .output()
        .ok()?;
    let muted = String::from_utf8_lossy(&mute.stdout).contains("yes");
    Some((level, muted))
}

fn set_sink(sink: &str, level: u32, muted: bool) {
    let _ = Command::new("pactl")
        .args(["set-sink-volume", sink, &level.to_string()])
        .status();
    let _ = Command::new("pactl")
        .args(["set-sink-mute", sink, if muted { "1" } else { "0" }])
        .status();
}

/// `$XDG_CACHE_HOME/clockwork/tones/<name>.wav`, else under `~/.cache`.
fn cache_file(name: &str) -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    let dir = dir.join("clockwork/tones");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join(format!("{}.wav", name.to_lowercase())))
}

const RATE: u32 = 44_100;

/// A decaying sine, the whole vocabulary of these tones.
fn bell(t: f32, frequency: f32, decay: f32) -> f32 {
    let envelope = (-t * decay).exp();
    (t * frequency * std::f32::consts::TAU).sin() * envelope
}

/// One tone as 16-bit mono PCM in a WAV container.
fn wav(name: &str) -> Vec<u8> {
    let seconds = match name {
        "Pulse" => 2.0,
        _ => 3.0,
    };
    let samples: Vec<i16> = (0..(RATE as f32 * seconds) as usize)
        .map(|index| {
            let t = index as f32 / RATE as f32;
            let value = match name {
                "Glass" => bell(t, 1568.0, 2.4) * 0.5 + bell(t, 3136.0, 3.5) * 0.25,
                "Pulse" => {
                    let beat = t % 0.5;
                    if beat < 0.18 {
                        bell(beat, 660.0, 8.0) * 0.6
                    } else {
                        0.0
                    }
                }
                "Morning" => {
                    let notes = [523.25, 659.25, 783.99, 1046.5];
                    let step = 0.35;
                    let index = (t / step) as usize;
                    match notes.get(index) {
                        Some(frequency) => bell(t - index as f32 * step, *frequency, 3.0) * 0.5,
                        None => 0.0,
                    }
                }
                "Silent" => 0.0,
                // Denial: a warm two-partial bell.
                _ => bell(t, 880.0, 1.6) * 0.5 + bell(t, 1320.0, 2.2) * 0.3,
            };
            (value.clamp(-1.0, 1.0) * i16::MAX as f32 * 0.35) as i16
        })
        .collect();
    let data = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tones_are_wav_files_and_differ() {
        let denial = wav("Denial");
        assert_eq!(&denial[..4], b"RIFF");
        assert_eq!(&denial[8..12], b"WAVE");
        let data = u32::from_le_bytes(denial[40..44].try_into().unwrap()) as usize;
        assert_eq!(denial.len(), 44 + data);
        assert_ne!(denial, wav("Glass"));
        // Silent is still a well-formed, silent file.
        let silent = wav("Silent");
        assert!(silent[44..].iter().all(|byte| *byte == 0));
    }
}
