//! The background half of Clock: rings saved alarms while the window is
//! closed and takes UnifiedPush messages for the app.
//!
//! It runs as a systemd user service, and Denial's push distributor
//! (`phonewave-pushd`) can also D-Bus activate it by name when a push arrives.
//! It registers as an `org.unifiedpush.Connector2` connector, keeps the
//! endpoint it is given, and shows every message as a notification. Alarms
//! are read from the same `clock.json` the window writes; while the window is
//! open it rings them itself, so the daemon stays quiet.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use futures_lite::{FutureExt as _, StreamExt as _};
use jiff::Zoned;
use serde::{Deserialize, Serialize};
use zbus::connection::Builder;
use zbus::zvariant::{OwnedValue, Value};
use zbus::{Connection, interface};

use crate::model::{self, Alarm, Saved};
use crate::notify;

/// Our bus name: the connector `phonewave-pushd` calls, and what activates us.
const NAME: &str = "io.github.coffeecode3d.Clockwork";
const CONNECTOR_PATH: &str = "/org/unifiedpush/Connector";
const DISTRIBUTOR: &str = "org.unifiedpush.Distributor.phonewave";
const DISTRIBUTOR_PATH: &str = "/org/unifiedpush/Distributor";
const DISTRIBUTOR_INTERFACE: &str = "org.unifiedpush.Distributor2";
/// How often the saved alarms are looked at again.
const TICK: Duration = Duration::from_secs(1);
/// How long a snoozed alarm waits.
const SNOOZE: i64 = 5 * 60;
/// The gap between repeats of a ringing alarm's tone.
const TONE_GAP: Duration = Duration::from_secs(4);
/// How long an undismissed alarm keeps ringing before it gives up.
const ALARM_MAX: Duration = Duration::from_secs(10 * 60);

/// What a notification action asked for, shared by the action watcher and
/// the scheduler.
#[derive(Default)]
struct Shared {
    /// The alarm that last rang, for Snooze.
    last: Option<Alarm>,
    /// The notification this daemon posted, so another app's buttons are
    /// not taken as its own.
    notification: Option<u32>,
    /// When the tone last played, so it repeats while the alarm stands.
    tone_at: Option<Instant>,
    /// When the alarm first rang, to give up after `ALARM_MAX`.
    rang_at: Option<Instant>,
}

type Actions = Arc<Mutex<Shared>>;

pub fn run() {
    if let Err(error) = async_io::block_on(serve()) {
        eprintln!("clock: alarm daemon: {error}");
        std::process::exit(1);
    }
}

async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let connection = match Builder::session()?
        .serve_at(CONNECTOR_PATH, Connector)?
        .name(NAME)?
        .build()
        .await
    {
        Ok(connection) => connection,
        // D-Bus activation started another instance first: nothing to do.
        Err(zbus::Error::NameTaken) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let actions = Actions::default();
    register(&connection).await;
    schedule(connection.clone(), actions.clone())
        .or(watch_actions(connection, actions))
        .await;
    Ok(())
}

/// The `org.unifiedpush.Connector2` side: the distributor calls these when an
/// endpoint is made, a message arrives, or the registration is dropped.
struct Connector;

#[interface(name = "org.unifiedpush.Connector2")]
impl Connector {
    async fn new_endpoint(
        &self,
        args: HashMap<String, OwnedValue>,
        #[zbus(connection)] connection: &Connection,
    ) {
        let endpoint = dict_string(&args, "endpoint").unwrap_or_default();
        let token = dict_string(&args, "token").unwrap_or_default();
        let changed = load_push().endpoint != endpoint;
        save_push(&Push {
            token,
            endpoint: endpoint.clone(),
        });
        if changed {
            let body = if endpoint.is_empty() {
                "Push is registered.".to_owned()
            } else {
                endpoint
            };
            let _ = notify::post(connection, "Clock push", &body, notify::Kind::Plain).await;
        }
    }

    async fn message(
        &self,
        args: HashMap<String, OwnedValue>,
        #[zbus(connection)] connection: &Connection,
    ) {
        let Some(message) = dict_bytes(&args, "message") else {
            return;
        };
        let text = String::from_utf8_lossy(&message);
        let mut short: String = text.chars().take(400).collect();
        if text.chars().count() > 400 {
            short.push('…');
        }
        let summary = if short.is_empty() {
            "Clock push"
        } else {
            short.as_str()
        };
        let _ = notify::post(connection, summary, "", notify::Kind::Plain).await;
    }

    async fn unregistered(&self, _args: HashMap<String, OwnedValue>) {
        clear_push();
    }
}

/// Asks Denial's push distributor for an endpoint, with the token this app
/// keeps across launches. Missing distributor or disabled push is not fatal:
/// the clock still rings its own alarms.
async fn register(connection: &Connection) {
    let push = load_push();
    let token = if push.token.is_empty() {
        new_token()
    } else {
        push.token
    };
    let mut args: HashMap<&str, Value<'_>> = HashMap::new();
    args.insert("service", Value::from(NAME));
    args.insert("token", Value::from(token.as_str()));
    args.insert("description", Value::from("Clock alarms"));
    save_push(&Push {
        token: token.clone(),
        endpoint: push.endpoint,
    });
    if let Err(error) = connection
        .call_method(
            Some(DISTRIBUTOR),
            DISTRIBUTOR_PATH,
            Some(DISTRIBUTOR_INTERFACE),
            "Register",
            &(args,),
        )
        .await
    {
        eprintln!("clock: registering for push: {error}");
    }
}

/// Watches the saved alarms and the clock, and rings what falls due.
async fn schedule(connection: Connection, actions: Actions) {
    let path = model::config_path();
    let mut saved = model::load_saved();
    let mut stamp = path.as_deref().and_then(modified);
    // A minute of grace at startup, so an alarm from just before the daemon
    // started still rings.
    let mut last = Zoned::now()
        .checked_sub(jiff::Span::new().seconds(60))
        .unwrap_or_else(|_| Zoned::now());
    loop {
        async_io::Timer::after(TICK).await;
        if let Some(path) = &path
            && let Some(current) = modified(path)
            && Some(current) != stamp
        {
            saved = model::load(path);
            stamp = Some(current);
        }
        let now = Zoned::now();
        // The open window rings alarms itself, so only one of them speaks.
        if !ui_running() {
            let due = due(&saved, &last, &now);
            for alarm in due {
                ring(&connection, &alarm, saved.hour24, &actions).await;
                // A once alarm is done after its one ring, as in the window.
                if alarm.days.is_empty()
                    && let Some(entry) = saved.alarms.iter_mut().find(|each| each.id == alarm.id)
                {
                    entry.enabled = false;
                    if let Some(path) = &path {
                        let _ = model::save(path, &saved);
                        stamp = modified(path);
                    }
                }
            }
        }
        // A snooze set from a notification lives in the runtime file, so the
        // window can show or cancel it too. The open window rings it itself.
        if !ui_running()
            && let Some(snooze) = model::read_snooze()
            && snooze.at <= now.timestamp().as_second()
        {
            model::clear_snooze();
            let alarm = saved
                .alarms
                .iter()
                .find(|alarm| alarm.id == snooze.id)
                .cloned()
                .or_else(|| {
                    actions
                        .lock()
                        .unwrap()
                        .last
                        .clone()
                        .filter(|alarm| alarm.id == snooze.id)
                });
            if let Some(alarm) = alarm {
                ring(&connection, &alarm, saved.hour24, &actions).await;
            }
        }
        // A countdown the window shared rings here when it is closed.
        if !ui_running()
            && let Some(timer) = model::read_timer()
            && timer.at <= now.timestamp().as_second()
        {
            model::clear_timer();
            let alarm_ringing = actions.lock().unwrap().notification.is_some();
            if !alarm_ringing {
                crate::sound::hold(saved.alarm_volume);
            }
            crate::sound::play(&timer.sound, saved.alarm_volume);
            if timer.vibrate {
                crate::sound::vibrate();
            }
            if let Err(error) =
                notify::post(&connection, "Timer finished", "", notify::Kind::Timer).await
            {
                eprintln!("clock: timer notification: {error}");
            }
            if !alarm_ringing {
                // One-shot: a countdown has no ringing screen to release it.
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_secs(10));
                    crate::sound::release();
                });
            }
        }
        // An alarm keeps sounding until its notification is handled: it is
        // not a chime, and one tone is not enough to wake anyone.
        let expired = {
            let mut shared = actions.lock().unwrap();
            if shared.rang_at.is_some_and(|at| at.elapsed() >= ALARM_MAX) {
                shared.rang_at = None;
                shared.last = None;
                shared.notification.take()
            } else {
                None
            }
        };
        if let Some(id) = expired {
            notify::close(&connection, id).await;
            crate::sound::release();
        }
        let tone = {
            let mut shared = actions.lock().unwrap();
            let ours = shared.notification.is_some()
                && shared.rang_at.is_some()
                && !ui_running()
                && shared.tone_at.is_none_or(|at| at.elapsed() >= TONE_GAP);
            if ours {
                shared.tone_at = Some(Instant::now());
                shared.last.clone()
            } else {
                None
            }
        };
        if let Some(alarm) = tone {
            eprintln!("clock: tone {}", alarm.id);
            crate::sound::hold(saved.alarm_volume);
            crate::sound::play(&alarm.sound, saved.alarm_volume);
        }
        last = now;
    }
}

/// Rings one alarm: remembers it for Snooze, hands it to a window opened from
/// the notification, and posts it.
async fn ring(connection: &Connection, alarm: &Alarm, hour24: bool, actions: &Actions) {
    {
        let mut shared = actions.lock().unwrap();
        shared.last = Some(alarm.clone());
        // The scheduler plays it on the next tick, and then repeats it.
        shared.tone_at = None;
        shared.rang_at = Some(Instant::now());
    }
    if let Some(path) = model::ring_path() {
        let ring = model::Ring {
            id: alarm.id,
            at: Zoned::now().timestamp().as_second(),
        };
        if let Ok(bytes) = serde_json::to_vec(&ring) {
            let _ = std::fs::write(path, bytes);
        }
    }
    eprintln!("clock: ringing alarm {}", alarm.id);
    let id = notify::post(
        connection,
        &format!("Alarm · {}", alarm.time_label(hour24)),
        &alarm.label,
        notify::Kind::Alarm,
    )
    .await;
    match id {
        Ok(id) => {
            eprintln!("clock: alarm notification {id}");
            actions.lock().unwrap().notification = Some(id);
        }
        Err(error) => eprintln!("clock: alarm notification: {error}"),
    }
}

/// Takes the notification's buttons: Open brings up the window, Snooze rings
/// again in five minutes, Dismiss forgets it.
async fn watch_actions(connection: Connection, actions: Actions) {
    let Ok(mut stream) = notify::signal_stream(&connection).await else {
        return;
    };
    while let Some(Ok(message)) = stream.next().await {
        match message.header().member().map(|member| member.as_str()) {
            Some("ActionInvoked") => {
                let Ok((id, action)) = message.body().deserialize::<(u32, String)>() else {
                    continue;
                };
                if actions.lock().unwrap().notification != Some(id) {
                    continue;
                }
                match action.as_str() {
                    "default" | "open" => {
                        {
                            let mut shared = actions.lock().unwrap();
                            shared.notification = None;
                            shared.last = None;
                            shared.rang_at = None;
                        }
                        notify::close(&connection, id).await;
                        crate::sound::release();
                        open_window();
                    }
                    "snooze" => {
                        let snoozed = {
                            let mut shared = actions.lock().unwrap();
                            let alarm = shared.last.clone();
                            shared.notification = None;
                            shared.rang_at = None;
                            alarm
                        };
                        // The window and the daemon share the snooze, so it can
                        // be seen and cancelled from either.
                        if let Some(alarm) = snoozed {
                            let at = Zoned::now()
                                .checked_add(jiff::Span::new().seconds(SNOOZE))
                                .unwrap_or_else(|_| Zoned::now());
                            model::write_snooze(model::Snooze {
                                id: alarm.id,
                                at: at.timestamp().as_second(),
                            });
                            // A once alarm was retired when it rang; a snooze
                            // puts it back on, and its row keeps showing it.
                            if alarm.days.is_empty()
                                && let Some(path) = model::config_path()
                            {
                                let mut saved = model::load(&path);
                                if let Some(entry) =
                                    saved.alarms.iter_mut().find(|each| each.id == alarm.id)
                                {
                                    entry.enabled = true;
                                    let _ = model::save(&path, &saved);
                                }
                            }
                        }
                        notify::close(&connection, id).await;
                        let _ = notify::post_note(
                            &connection,
                            "Alarm snoozed",
                            "Rings again in 5 minutes",
                        )
                        .await;
                        crate::sound::release();
                    }
                    "stop" => {
                        {
                            let mut shared = actions.lock().unwrap();
                            shared.notification = None;
                            shared.last = None;
                            shared.rang_at = None;
                        }
                        notify::close(&connection, id).await;
                        crate::sound::release();
                    }
                    _ => {}
                }
            }
            // Swiping the notification away is a dismissal too.
            Some("NotificationClosed") => {
                let Ok((id, _reason)) = message.body().deserialize::<(u32, u32)>() else {
                    continue;
                };
                let mut shared = actions.lock().unwrap();
                if shared.notification == Some(id) {
                    shared.notification = None;
                    shared.last = None;
                    shared.rang_at = None;
                    drop(shared);
                    crate::sound::release();
                }
            }
            _ => {}
        }
    }
}

/// Opens the Clock window in the user session, outside this service's cgroup.
fn open_window() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let spawned = std::process::Command::new("systemd-run")
        .args(["--user", "--collect", "--quiet"])
        .arg(&exe)
        .spawn();
    if spawned.is_err() {
        let _ = std::process::Command::new(exe).spawn();
    }
}

/// Every enabled alarm whose next ring fell between `last` and `now`, no more
/// than ten minutes late.
fn due(saved: &Saved, last: &Zoned, now: &Zoned) -> Vec<Alarm> {
    let late = now.timestamp().as_second();
    saved
        .alarms
        .iter()
        .filter(|alarm| alarm.enabled)
        .filter(|alarm| {
            alarm.next_after(last).is_some_and(|at| {
                at.timestamp().as_second() <= late
                    && late - at.timestamp().as_second() <= model::LATE_LIMIT
            })
        })
        .cloned()
        .collect()
}

/// Whether the Clock window is open; the daemon leaves alarms to it then.
fn ui_running() -> bool {
    let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") else {
        return false;
    };
    std::fs::read_to_string(Path::new(&dir).join("clockwork-ui.pid"))
        .ok()
        .and_then(|pid| pid.trim().parse::<u32>().ok())
        .is_some_and(|pid| {
            std::fs::read_to_string(format!("/proc/{pid}/comm"))
                .is_ok_and(|name| name.trim() == "clock")
        })
}

fn dict_string(args: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    args.get(key)
        .and_then(|value| String::try_from(value.try_clone().ok()?).ok())
}

fn dict_bytes(args: &HashMap<String, OwnedValue>, key: &str) -> Option<Vec<u8>> {
    args.get(key)
        .and_then(|value| Vec::<u8>::try_from(value.try_clone().ok()?).ok())
}

/// The push registration: the token the distributor knows us by, and where
/// messages for it go.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Push {
    #[serde(default)]
    token: String,
    #[serde(default)]
    endpoint: String,
}

fn push_path() -> Option<PathBuf> {
    model::config_path().map(|path| path.with_file_name("clock-push.json"))
}

fn load_push() -> Push {
    push_path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_push(push: &Push) {
    let Some(path) = push_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(push) {
        let _ = std::fs::write(path, bytes);
    }
}

fn clear_push() {
    if let Some(path) = push_path() {
        let _ = std::fs::remove_file(path);
    }
}

/// A stable random token for the distributor; the fallback only needs to be
/// unique enough when /dev/urandom cannot be read.
fn new_token() -> String {
    let mut bytes = [0u8; 16];
    let read = std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .is_ok();
    if !read {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|now| now.as_nanos())
            .unwrap_or_default();
        bytes = now.to_le_bytes()[..16].try_into().unwrap_or_default();
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Days;
    use jiff::civil::Weekday;

    fn at(text: &str) -> Zoned {
        text.parse().expect("a valid zoned time")
    }

    #[test]
    fn an_alarm_is_due_once_between_checks() {
        let mut alarm = Alarm::new(3, 7, 30);
        alarm.days = Days::default().toggle(Weekday::Monday);
        let saved = Saved {
            alarms: vec![alarm],
            ..Saved::default()
        };
        let monday = at("2026-12-21T07:30:20[Europe/Berlin]");
        assert_eq!(
            due(&saved, &at("2026-12-21T07:29:50[Europe/Berlin]"), &monday).len(),
            1
        );
        // The next second starts after it: not again.
        assert!(due(&saved, &monday, &at("2026-12-21T07:30:21[Europe/Berlin]")).is_empty());
        // A disabled alarm never rings.
        let saved = Saved {
            alarms: vec![Alarm {
                enabled: false,
                ..saved.alarms[0].clone()
            }],
            ..Saved::default()
        };
        assert!(due(&saved, &at("2026-12-21T07:29:50[Europe/Berlin]"), &monday).is_empty());
    }

    #[test]
    fn a_push_round_trips_through_its_file() {
        let dir = std::env::temp_dir().join(format!("clock-push-{}", std::process::id()));
        let path = dir.join("clock-push.json");
        std::fs::create_dir_all(&dir).expect("made");
        let push = Push {
            token: "abc".into(),
            endpoint: "https://ntfy.sh/clock".into(),
        };
        std::fs::write(&path, serde_json::to_vec(&push).unwrap()).expect("written");
        let read: Push = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(read, push);
        let _ = std::fs::remove_dir_all(dir);
        // A missing or damaged file is an empty registration.
        let empty: Push = serde_json::from_slice::<Push>(b"{}").unwrap();
        assert!(empty.token.is_empty());
    }
}
