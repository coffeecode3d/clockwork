//! What the clock keeps and the arithmetic behind it: alarms on a weekly
//! repeat, the countdown and the stopwatch. No GPUI here, so the time logic
//! is tested without a window.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jiff::civil::{Time, Weekday};
use jiff::tz::TimeZone;
use jiff::{Span, Zoned};
use serde::{Deserialize, Serialize};

/// Most laps the stopwatch keeps: the list is bounded like every other.
pub const LAP_LIMIT: usize = 100;
/// Most alarms and world clocks saved.
pub const ALARM_LIMIT: usize = 64;
pub const WORLD_LIMIT: usize = 32;
/// An alarm missed by more than this rings no more; its next day does.
pub const LATE_LIMIT: i64 = 600;

/// The screens of the app, in tab-bar order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Clock,
    Alarms,
    Timer,
    Stopwatch,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::Clock, Tab::Alarms, Tab::Timer, Tab::Stopwatch];

    pub fn index(self) -> usize {
        match self {
            Tab::Clock => 0,
            Tab::Alarms => 1,
            Tab::Timer => 2,
            Tab::Stopwatch => 3,
        }
    }

    /// The tab named on the command line, if it is one.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "clock" => Some(Tab::Clock),
            "alarms" | "alarm" => Some(Tab::Alarms),
            "timer" => Some(Tab::Timer),
            "stopwatch" => Some(Tab::Stopwatch),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Tab::Clock => "Clock",
            Tab::Alarms => "Alarms",
            Tab::Timer => "Timer",
            Tab::Stopwatch => "Stopwatch",
        }
    }
}

/// The days an alarm rings, as bits from Monday (bit 0) to Sunday (bit 6).
/// Empty means once: the next occurrence of its time, then it is done.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Days(pub u8);

impl Days {
    pub const EVERY: Days = Days(0b111_1111);
    pub const WEEKDAYS: Days = Days(0b001_1111);
    pub const WEEKENDS: Days = Days(0b110_0000);
    const MASK: u8 = 0b111_1111;

    pub fn is_empty(self) -> bool {
        self.0 & Self::MASK == 0
    }

    pub fn contains(self, day: Weekday) -> bool {
        self.is_empty() || self.0 & (1 << day.to_monday_zero_offset()) != 0
    }

    pub fn toggle(self, day: Weekday) -> Self {
        Self(self.0 ^ (1 << day.to_monday_zero_offset()) & Self::MASK)
    }

    pub fn bits(self, day: Weekday) -> bool {
        self.0 & (1 << day.to_monday_zero_offset()) != 0
    }

    /// What the row says under the time.
    pub fn summary(self) -> String {
        let mask = self.0 & Self::MASK;
        if mask == 0 {
            "Once".to_owned()
        } else if mask == Self::EVERY.0 {
            "Every day".to_owned()
        } else if mask == Self::WEEKDAYS.0 {
            "Weekdays".to_owned()
        } else if mask == Self::WEEKENDS.0 {
            "Weekends".to_owned()
        } else {
            const NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
            NAMES
                .iter()
                .enumerate()
                .filter(|(bit, _)| mask & (1 << bit) != 0)
                .map(|(_, name)| *name)
                .collect::<Vec<_>>()
                .join(", ")
        }
    }
}

/// One alarm.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alarm {
    pub id: u64,
    pub hour: u8,
    pub minute: u8,
    #[serde(default)]
    pub days: Days,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub label: String,
    /// The alarm tone's name; `sound::SOUNDS` has the choices.
    #[serde(default = "denial_tone")]
    pub sound: String,
    /// Whether the phone also buzzes.
    #[serde(default = "yes")]
    pub vibrate: bool,
}

fn denial_tone() -> String {
    "Denial".to_owned()
}

fn yes() -> bool {
    true
}

impl Alarm {
    pub fn new(id: u64, hour: u8, minute: u8) -> Self {
        Self {
            id,
            hour: hour % 24,
            minute: minute % 60,
            days: Days::default(),
            enabled: true,
            label: String::new(),
            sound: denial_tone(),
            vibrate: true,
        }
    }

    pub fn time_label(&self, hour24: bool) -> String {
        format_clock(self.hour, self.minute, hour24)
    }

    /// The next time this alarm rings strictly after `after`, in its zone.
    /// A weekly alarm keeps its repeat; a once alarm is checked for the next
    /// eight days so the caller can show it and then retire it.
    pub fn next_after(&self, after: &Zoned) -> Option<Zoned> {
        let zone = after.time_zone().clone();
        let start = after.datetime();
        let after_second = i64::from(start.hour()) * 3600
            + i64::from(start.minute()) * 60
            + i64::from(start.second());
        let target = i64::from(self.hour) * 3600 + i64::from(self.minute) * 60;
        for ahead in 0..=7 {
            let Ok(date) = start.date().checked_add(Span::new().days(ahead)) else {
                continue;
            };
            if !self.days.contains(date.weekday()) {
                continue;
            }
            if ahead == 0 && target <= after_second {
                continue;
            }
            let Ok(time) = Time::new(self.hour as i8, self.minute as i8, 0, 0) else {
                continue;
            };
            let Ok(candidate) = zone.to_zoned(date.to_datetime(time)) else {
                // A time skipped by a DST jump: try the next day.
                continue;
            };
            if candidate.timestamp() > after.timestamp() {
                return Some(candidate);
            }
        }
        None
    }
}

/// A countdown that can run, pause and be topped up.
#[derive(Clone, Debug, Default)]
pub struct Countdown {
    length: Duration,
    left: Duration,
    running: Option<Instant>,
}

impl Countdown {
    pub fn length(&self) -> Duration {
        self.length
    }

    pub fn remaining(&self, now: Instant) -> Duration {
        match self.running {
            Some(at) => self.left.saturating_sub(now.saturating_duration_since(at)),
            None => self.left,
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// 0 at the start, 1 when the time is up.
    pub fn progress(&self, now: Instant) -> f32 {
        if self.length.is_zero() {
            return 1.0;
        }
        let left = self.remaining(now).as_secs_f32() / self.length.as_secs_f32();
        1.0 - left.clamp(0.0, 1.0)
    }

    pub fn set(&mut self, length: Duration) {
        self.length = length;
        self.left = length;
        self.running = None;
    }

    pub fn add(&mut self, extra: Duration) {
        self.length += extra;
        self.left += extra;
    }

    pub fn start(&mut self, now: Instant) {
        if self.running.is_none() && !self.left.is_zero() {
            self.running = Some(now);
        }
    }

    pub fn pause(&mut self, now: Instant) {
        if let Some(at) = self.running.take() {
            self.left = self.left.saturating_sub(now.saturating_duration_since(at));
        }
    }

    pub fn reset(&mut self) {
        self.running = None;
        self.left = self.length;
    }

    /// Keeps the time that had elapsed, for a timer that ran out.
    pub fn expire(&mut self) {
        self.running = None;
        self.left = Duration::ZERO;
    }
}

/// A stopwatch with laps, newest first.
#[derive(Clone, Debug, Default)]
pub struct Stopwatch {
    banked: Duration,
    running: Option<Instant>,
    laps: Vec<Duration>,
}

impl Stopwatch {
    pub fn elapsed(&self, now: Instant) -> Duration {
        match self.running {
            Some(at) => self.banked + now.saturating_duration_since(at),
            None => self.banked,
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    pub fn toggle(&mut self, now: Instant) {
        match self.running.take() {
            Some(at) => self.banked += now.saturating_duration_since(at),
            None => self.running = Some(now),
        }
    }

    /// Takes a lap while running: the total at that moment.
    pub fn lap(&mut self, now: Instant) {
        if self.running.is_some() && self.laps.len() < LAP_LIMIT {
            let elapsed = self.elapsed(now);
            if self.laps.first() != Some(&elapsed) {
                self.laps.insert(0, elapsed);
            }
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn laps(&self) -> &[Duration] {
        &self.laps
    }
}

/// What the app keeps between launches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    #[serde(default)]
    pub alarms: Vec<Alarm>,
    #[serde(default)]
    pub world: Vec<String>,
    /// 24-hour time; false shows 7:05 PM. Older files had no choice.
    #[serde(default = "hour_24")]
    pub hour24: bool,
    /// Alarm loudness in percent of each output's volume.
    #[serde(default = "full_volume")]
    pub alarm_volume: u8,
}

fn full_volume() -> u8 {
    100
}

fn hour_24() -> bool {
    true
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            alarms: Vec::new(),
            world: Vec::new(),
            hour24: true,
            alarm_volume: full_volume(),
        }
    }
}

/// The alarm the background daemon last rang, so a window opened from its
/// notification can show the ringing screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ring {
    pub id: u64,
    /// Unix seconds, so a stale file is ignored.
    pub at: i64,
}

/// A snoozed alarm, shared by the window and the daemon through the
/// runtime directory so either can show or cancel it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snooze {
    pub id: u64,
    /// Unix seconds when it rings again.
    pub at: i64,
}

/// A countdown running while the window may be closed, shared the same way.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimerRun {
    /// Unix seconds when it ends.
    pub at: i64,
    /// The whole countdown in seconds, for the progress it shows.
    pub length: i64,
    pub sound: String,
    pub vibrate: bool,
}

/// `$XDG_RUNTIME_DIR/clockwork-timer.json`.
pub fn timer_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .map(|dir| dir.join("clockwork-timer.json"))
}

pub fn read_timer() -> Option<TimerRun> {
    let path = timer_path()?;
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

pub fn write_timer(timer: TimerRun) {
    if let Some(path) = timer_path()
        && let Ok(bytes) = serde_json::to_vec(&timer)
    {
        let _ = std::fs::write(path, bytes);
    }
}

pub fn clear_timer() {
    if let Some(path) = timer_path() {
        let _ = std::fs::remove_file(path);
    }
}

/// `$XDG_RUNTIME_DIR/clockwork-snooze.json`.
pub fn snooze_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .map(|dir| dir.join("clockwork-snooze.json"))
}

pub fn read_snooze() -> Option<Snooze> {
    let path = snooze_path()?;
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

pub fn write_snooze(snooze: Snooze) {
    if let Some(path) = snooze_path()
        && let Ok(bytes) = serde_json::to_vec(&snooze)
    {
        let _ = std::fs::write(path, bytes);
    }
}

pub fn clear_snooze() {
    if let Some(path) = snooze_path() {
        let _ = std::fs::remove_file(path);
    }
}

/// `$XDG_RUNTIME_DIR/clockwork-ring.json`, handed from the daemon to the window.
pub fn ring_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .map(|dir| dir.join("clockwork-ring.json"))
}

/// Reads and removes the daemon's ring record.
pub fn take_ring() -> Option<Ring> {
    let path = ring_path()?;
    let bytes = std::fs::read(&path).ok()?;
    let _ = std::fs::remove_file(path);
    serde_json::from_slice(&bytes).ok()
}

/// `$XDG_CONFIG_HOME/clockwork/clock.json`, else `~/.config/clockwork/clock.json`.
pub fn config_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("clockwork/clock.json"))
}

fn config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
}

/// Where the app this one grew out of kept its alarms, before it had its own
/// name. Read once and copied forward.
fn legacy_config_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("denial/clock.json"))
}

/// The saved alarms and world clocks, moving an older file to this app's own
/// place the first time.
pub fn load_saved() -> Saved {
    let Some(path) = config_path() else {
        return Saved::default();
    };
    if !path.exists()
        && let Some(legacy) = legacy_config_path()
        && legacy.exists()
    {
        let saved = load(&legacy);
        let _ = save(&path, &saved);
        return saved;
    }
    load(&path)
}

/// Reads what was saved; anything missing or unreadable is the default.
pub fn load(path: &Path) -> Saved {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Replaces the saved file in one piece, so a crash mid-write leaves the old one.
pub fn save(path: &Path, saved: &Saved) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(saved)?;
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, bytes)?;
    std::fs::rename(temporary, path)
}

/// The hour as the chosen format shows it, and its AM/PM suffix (empty in
/// 24-hour time).
pub fn clock_parts(hour: u8, hour24: bool) -> (u8, &'static str) {
    if hour24 {
        return (hour, "");
    }
    let suffix = if hour < 12 { "AM" } else { "PM" };
    (
        match hour % 12 {
            0 => 12,
            other => other,
        },
        suffix,
    )
}

/// A clock time as people read it.
pub fn format_clock(hour: u8, minute: u8, hour24: bool) -> String {
    let (hour, suffix) = clock_parts(hour, hour24);
    if suffix.is_empty() {
        format!("{hour:02}:{minute:02}")
    } else {
        format!("{hour}:{minute:02} {suffix}")
    }
}

/// A duration as a countdown: `M:SS`, or `H:MM:SS` past an hour.
pub fn format_countdown(duration: Duration) -> String {
    let total = duration.as_secs();
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// A duration as a stopwatch: hundredths, `M:SS.CC` or `H:MM:SS.CC`.
pub fn format_stopwatch(duration: Duration) -> String {
    let total = duration.as_secs();
    let hundredths = duration.subsec_millis() / 10;
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}.{hundredths:02}")
    } else {
        format!("{minutes}:{seconds:02}.{hundredths:02}")
    }
}

/// The city of an IANA zone name, for a row's title.
pub fn city(zone: &str) -> String {
    zone.rsplit('/').next().unwrap_or(zone).replace('_', " ")
}

/// Where `zone` is at `now`, if the zone is known.
pub fn zone_now(zone: &str, now: &Zoned) -> Option<Zoned> {
    let zone = TimeZone::get(zone).ok()?;
    Some(now.timestamp().to_zoned(zone))
}

/// Whole days from the local date to the zone's: +1 when it is tomorrow there.
pub fn day_offset(local: &Zoned, zoned: &Zoned) -> i32 {
    zoned
        .date()
        .since(local.date())
        .map(|span| span.get_days())
        .unwrap_or(0)
}

/// The zones offered when adding a world clock, west to east.
pub const ZONES: [(&str, &str); 31] = [
    ("Honolulu", "Pacific/Honolulu"),
    ("Anchorage", "America/Anchorage"),
    ("Los Angeles", "America/Los_Angeles"),
    ("Denver", "America/Denver"),
    ("Chicago", "America/Chicago"),
    ("New York", "America/New_York"),
    ("São Paulo", "America/Sao_Paulo"),
    ("UTC", "UTC"),
    ("London", "Europe/London"),
    ("Lisbon", "Europe/Lisbon"),
    ("Paris", "Europe/Paris"),
    ("Berlin", "Europe/Berlin"),
    ("Rome", "Europe/Rome"),
    ("Madrid", "Europe/Madrid"),
    ("Athens", "Europe/Athens"),
    ("Istanbul", "Europe/Istanbul"),
    ("Moscow", "Europe/Moscow"),
    ("Cairo", "Africa/Cairo"),
    ("Johannesburg", "Africa/Johannesburg"),
    ("Dubai", "Asia/Dubai"),
    ("Karachi", "Asia/Karachi"),
    ("Kolkata", "Asia/Kolkata"),
    ("Bangkok", "Asia/Bangkok"),
    ("Singapore", "Asia/Singapore"),
    ("Shanghai", "Asia/Shanghai"),
    ("Hong Kong", "Asia/Hong_Kong"),
    ("Taipei", "Asia/Taipei"),
    ("Seoul", "Asia/Seoul"),
    ("Tokyo", "Asia/Tokyo"),
    ("Sydney", "Australia/Sydney"),
    ("Auckland", "Pacific/Auckland"),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Zoned {
        text.parse().expect("a valid zoned time")
    }

    #[test]
    fn weekdays_read_and_toggle() {
        assert_eq!(Days::EVERY.summary(), "Every day");
        assert_eq!(Days::WEEKDAYS.summary(), "Weekdays");
        assert_eq!(Days::WEEKENDS.summary(), "Weekends");
        assert_eq!(Days::default().summary(), "Once");
        let some = Days::default()
            .toggle(Weekday::Monday)
            .toggle(Weekday::Friday);
        assert_eq!(some.summary(), "Mon, Fri");
        assert!(some.contains(Weekday::Monday) && !some.contains(Weekday::Tuesday));
        // A once alarm has no day of its own: every day may ring it.
        assert!(Days::default().contains(Weekday::Sunday));
        assert_eq!(
            some.toggle(Weekday::Friday),
            Days::default().toggle(Weekday::Monday)
        );
    }

    #[test]
    fn the_next_ring_is_the_next_matching_moment() {
        // Wednesday 10:00 local, in a fixed zone so the test says the same anywhere.
        let now = at("2026-12-16T10:00:00[Europe/Berlin]");
        let mut alarm = Alarm::new(1, 9, 30);
        // Every day: tomorrow morning, since 09:30 today has passed.
        assert_eq!(
            alarm.next_after(&now).map(|t| t.to_string()),
            Some("2026-12-17T09:30:00+01:00[Europe/Berlin]".to_owned())
        );
        // Monday only: the Monday after.
        alarm.days = Days::default().toggle(Weekday::Monday);
        assert_eq!(
            alarm.next_after(&now).map(|t| t.to_string()),
            Some("2026-12-21T09:30:00+01:00[Europe/Berlin]".to_owned())
        );
        // Later today: still today.
        alarm.days = Days::default();
        alarm.hour = 23;
        assert_eq!(
            alarm.next_after(&now).map(|t| t.date().to_string()),
            Some("2026-12-16".to_owned())
        );
    }

    #[test]
    fn the_clock_and_durations_read() {
        assert_eq!(format_clock(7, 5, true), "07:05");
        assert_eq!(format_clock(0, 5, false), "12:05 AM");
        assert_eq!(format_clock(12, 0, false), "12:00 PM");
        assert_eq!(format_clock(13, 5, false), "1:05 PM");
        assert_eq!(format_clock(7, 5, false), "7:05 AM");
        assert_eq!(format_countdown(Duration::from_secs(65)), "1:05");
        assert_eq!(format_countdown(Duration::from_secs(3_725)), "1:02:05");
        assert_eq!(format_stopwatch(Duration::from_millis(65_430)), "1:05.43");
        assert_eq!(
            format_stopwatch(Duration::from_millis(3_725_070)),
            "1:02:05.07"
        );
    }

    #[test]
    fn the_countdown_runs_pauses_and_is_topped_up() {
        let now = Instant::now();
        let mut countdown = Countdown::default();
        countdown.set(Duration::from_secs(60));
        assert_eq!(countdown.remaining(now), Duration::from_secs(60));
        countdown.start(now);
        assert_eq!(
            countdown.remaining(now + Duration::from_secs(20)),
            Duration::from_secs(40)
        );
        countdown.pause(now + Duration::from_secs(20));
        assert_eq!(
            countdown.remaining(now + Duration::from_secs(500)),
            Duration::from_secs(40)
        );
        countdown.add(Duration::from_secs(60));
        assert_eq!(countdown.remaining(now), Duration::from_secs(100));
        countdown.start(now);
        countdown.expire();
        assert!(countdown.remaining(now).is_zero());
        countdown.reset();
        assert_eq!(countdown.remaining(now), countdown.length());
    }

    #[test]
    fn the_stopwatch_laps_newest_first() {
        let now = Instant::now();
        let mut watch = Stopwatch::default();
        watch.toggle(now);
        watch.lap(now + Duration::from_secs(5));
        watch.lap(now + Duration::from_secs(9));
        assert_eq!(
            watch.laps(),
            &[Duration::from_secs(9), Duration::from_secs(5)]
        );
        watch.toggle(now + Duration::from_secs(10));
        assert_eq!(
            watch.elapsed(now + Duration::from_secs(50)),
            Duration::from_secs(10)
        );
        // A lap needs the watch running.
        watch.lap(now + Duration::from_secs(11));
        assert_eq!(watch.laps().len(), 2);
        watch.reset();
        assert!(watch.laps().is_empty() && watch.elapsed(now).is_zero());
    }

    #[test]
    fn a_saved_file_round_trips_and_bad_bytes_are_the_default() {
        let dir = std::env::temp_dir().join(format!("clockwork-test-{}", std::process::id()));
        let path = dir.join("clock.json");
        let saved = Saved {
            alarms: vec![Alarm::new(7, 6, 45)],
            world: vec!["Europe/Berlin".to_owned()],
            hour24: false,
            alarm_volume: 100,
        };
        save(&path, &saved).expect("saved");
        assert_eq!(load(&path), saved);
        // A file from before the format choice keeps 24-hour time.
        std::fs::write(&path, br#"{"alarms":[],"world":[]}"#).expect("written");
        assert!(load(&path).hour24);
        std::fs::write(&path, b"not json").expect("written");
        assert_eq!(load(&path), Saved::default());
        let _ = std::fs::remove_dir_all(dir);
    }
}
