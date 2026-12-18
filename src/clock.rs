//! The Clock window: a big local time, world clocks, alarms, a countdown and
//! a stopwatch, drawn to Denial's mobile materials (Islands,
//! denial/docs/MOBILE_APP_MATERIALS.md) with the pieces in `denial-look` and
//! `denial-look-gpui`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use denial_look::mobile::{
    CONTENT_EDGE, GESTURE_INSET, GROUP_HEIGHT, ISLAND_GAP, TAB_BAR, TOUCH, content_bottom,
    content_top,
};
use denial_look::{INSET, Look, SettingsWatch, Tween, decelerate, lerp, lerp_rgb, motion};
use denial_look_gpui::input::TextInput;
use denial_look_gpui::{
    Icon, backing, bar_fill, chip, control_fill, glass_group, icon, island, island_run, say, solid,
};
use gpui::{
    AnyElement, App, AsyncApp, Context, Div, ElementId, Entity, FocusHandle, Focusable, Font,
    FontWeight, Render, ScrollHandle, SharedString, Stateful, Subscription, Task, WeakEntity,
    Window, div, prelude::*, px, relative,
};
use jiff::Zoned;
use jiff::civil::Weekday;

use crate::Back;
use crate::model::{self, Alarm, Countdown, Days, Saved, Stopwatch, Tab};

/// Padding inside an island.
const PAD: f32 = 14.0;
/// The tab bar's sliding icon pill.
const PILL_WIDTH: f32 = 56.0;
const PILL_HEIGHT: f32 = 28.0;
const PILL_TOP: f32 = 6.0;
/// How long a snooze waits.
const SNOOZE: u64 = 5 * 60;

/// A sheet over the screen.
#[derive(Clone)]
enum Sheet {
    Alarm {
        /// Editing this alarm, or a new one when `None`.
        editing: Option<u64>,
        hour: u8,
        minute: u8,
        days: Days,
        enabled: bool,
        sound: String,
        vibrate: bool,
    },
    Zone,
    Settings,
}

/// An alarm that is going off.
#[derive(Clone)]
struct Ringing {
    alarm: Alarm,
}

/// The tab bar's pill travelling from one tab to another.
struct TabSlide {
    from: f32,
    to: f32,
    motion: Tween,
}

pub struct Clock {
    look: Look,
    font: Font,
    focus_handle: FocusHandle,
    tab: Tab,
    /// The pill's slide to the current tab, while it runs.
    tab_slide: Option<TabSlide>,
    /// The sheet or ringing screen sliding in.
    overlay_motion: Option<Tween>,
    /// The sheet sliding out, kept drawn until it is gone.
    closing: Option<Tween>,
    /// How far the current finger pan went, for a sideways swipe between tabs.
    swipe: gpui::Point<gpui::Pixels>,
    /// A pan is in progress: its momentum after the finger lifts is not a
    /// second swipe.
    swiping: bool,
    /// The page sliding in after a tab change: its starting offset and tween.
    content_slide: Option<(f32, Tween)>,
    /// 24-hour time; false shows 7:05 PM.
    hour24: bool,
    /// Alarm loudness, percent of each output's volume.
    alarm_volume: u8,
    /// When the alarm tone last played, so it repeats while ringing.
    tone_at: Option<Instant>,
    /// The alarm notification this window posted, to close or replace it.
    alarm_notification: Option<u32>,
    /// The finished countdown is ringing: its notification, last tone and
    /// whether it raised the outputs.
    timer_notification: Option<u32>,
    timer_tone_at: Option<Instant>,
    timer_held: bool,
    /// The local time as last drawn, and the moment the alarms were last checked.
    now: Zoned,
    last_check: Zoned,
    alarms: Vec<Alarm>,
    world: Vec<String>,
    countdown: Countdown,
    stopwatch: Stopwatch,
    ringing: Option<Ringing>,
    snoozed: Option<(Alarm, Zoned)>,
    sheet: Option<Sheet>,
    /// The label field of the alarm sheet.
    label: Option<Entity<TextInput>>,
    /// Where the status bar leaves the window, lp.
    status_top: f32,
    visible: bool,
    /// One offset per tab, so switching back finds the list where it was.
    scrolls: [ScrollHandle; 4],
    /// Where the saved alarms and world clocks live, when the system has a home.
    saved_at: Option<PathBuf>,
    /// The pid file the alarm daemon checks before it rings anything.
    ui_lock: Option<PathBuf>,
    _settings: Task<()>,
    _ticker: Task<()>,
    /// Takes the notification's buttons while the window runs.
    _actions: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Drop for Clock {
    fn drop(&mut self) {
        crate::sound::release();
        if let Some(path) = &self.ui_lock {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Focusable for Clock {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Clock {
    pub fn new(window: &mut Window, cx: &mut Context<Self>, tab: Tab) -> Self {
        let look = Look::load();
        let font = gpui::font(look.font_family(&cx.text_system().all_font_names()));
        let saved_at = model::config_path();
        let saved = model::load_saved();
        // A window opened from the daemon's alarm notification shows the alarm.
        let ringing = model::take_ring()
            .filter(|ring| {
                (Zoned::now().timestamp().as_second() - ring.at).abs() <= model::LATE_LIMIT
            })
            .and_then(|ring| {
                saved
                    .alarms
                    .iter()
                    .find(|alarm| alarm.id == ring.id)
                    .cloned()
            })
            .map(|alarm| Ringing { alarm });
        let overlay_motion = ringing.is_some().then(|| look.tween(motion::IN));
        let snoozed = model::read_snooze().and_then(|snooze| {
            let at = jiff::Timestamp::from_second(snooze.at)
                .ok()?
                .to_zoned(jiff::tz::TimeZone::system());
            saved
                .alarms
                .iter()
                .find(|alarm| alarm.id == snooze.id)
                .cloned()
                .map(|alarm| (alarm, at))
        });
        let ringing_at = ringing.is_some().then(Instant::now);
        // The alarm daemon reads this and leaves ringing to the open window.
        let ui_lock = std::env::var_os("XDG_RUNTIME_DIR")
            .map(|dir| std::path::PathBuf::from(dir).join("clockwork-ui.pid"));
        if let Some(path) = &ui_lock {
            let _ = std::fs::write(path, std::process::id().to_string());
        }
        let visible = window.visibility().is_visible();
        let mut subscriptions =
            vec![
                cx.observe_window_visibility(window, |this, visibility, _, cx| {
                    this.visible = visibility.is_visible();
                    cx.notify();
                }),
            ];
        let (status_top, insets) =
            denial_look_gpui::under_status_bar(window, cx, |this: &mut Self| &mut this.status_top);
        subscriptions.extend(insets);
        let view = Self {
            look,
            font,
            focus_handle: cx.focus_handle(),
            tab,
            tab_slide: None,
            swipe: gpui::Point::default(),
            swiping: false,
            content_slide: None,
            hour24: saved.hour24,
            alarm_volume: saved.alarm_volume,
            tone_at: ringing_at,
            alarm_notification: None,
            timer_notification: None,
            timer_tone_at: None,
            timer_held: false,
            now: Zoned::now(),
            last_check: Zoned::now(),
            alarms: saved.alarms,
            world: saved.world,
            countdown: Countdown::default(),
            stopwatch: Stopwatch::default(),
            overlay_motion,
            closing: None,
            ringing,
            snoozed,
            sheet: None,
            label: None,
            status_top,
            visible,
            scrolls: std::array::from_fn(|_| ScrollHandle::new()),
            saved_at,
            ui_lock,
            _settings: cx.spawn(async move |this, cx| Self::follow_settings(this, cx).await),
            _ticker: cx.spawn(async move |this, cx| Self::tick_forever(this, cx).await),
            _actions: cx.spawn(async move |this, cx| Self::follow_actions(this, cx).await),
            _subscriptions: subscriptions,
        };
        if let Some(ringing) = &view.ringing {
            crate::sound::hold(view.alarm_volume);
            crate::sound::play(&ringing.alarm.sound, view.alarm_volume);
            if ringing.alarm.vibrate {
                crate::sound::vibrate();
            }
        }
        view
    }

    /// Takes Denial's look afresh whenever its settings change.
    async fn follow_settings(this: WeakEntity<Self>, cx: &mut AsyncApp) {
        let mut watch = match SettingsWatch::new() {
            Ok(watch) => watch,
            Err(error) => return eprintln!("clock: following Denial's settings: {error}"),
        };
        loop {
            if let Err(error) = watch.changed().await {
                return eprintln!("clock: following Denial's settings: {error}");
            }
            let look = cx.background_spawn(async { Look::load() }).await;
            let taken = this.update(cx, |view, cx| view.take_look(look, cx));
            if taken.is_err() {
                return;
            }
        }
    }

    /// Takes the alarm notification's buttons while the window is open: the
    /// window rings its own alarms, so it also posts their notification.
    async fn follow_actions(this: WeakEntity<Self>, cx: &mut AsyncApp) {
        let Ok(connection) = zbus::Connection::session().await else {
            return;
        };
        let Ok(mut stream) = crate::notify::signal_stream(&connection).await else {
            return;
        };
        while let Some(Ok(message)) = futures_lite::StreamExt::next(&mut stream).await {
            if message
                .header()
                .member()
                .is_none_or(|member| member != "ActionInvoked")
            {
                continue;
            }
            let Ok((_id, action)) = message.body().deserialize::<(u32, String)>() else {
                continue;
            };
            if this
                .update(cx, |view, cx| view.notification_action(&action, cx))
                .is_err()
            {
                return;
            }
        }
    }

    fn notification_action(&mut self, action: &str, cx: &mut Context<Self>) {
        match action {
            "snooze" => self.snooze_alarm(cx),
            "stop" => self.stop_alarm(cx),
            // The window is already the thing that rang.
            "default" | "open" => cx.activate(true),
            _ => {}
        }
    }

    /// Posts the ringing alarm's notification, with its buttons.
    fn post_alarm(&self, alarm: &Alarm, cx: &mut Context<Self>) {
        let summary = format!("Alarm · {}", alarm.time_label(self.hour24));
        let body = alarm.label.clone();
        cx.spawn(async move |this, cx| {
            if let Ok(connection) = zbus::Connection::session().await
                && let Ok(id) =
                    crate::notify::post(&connection, &summary, &body, crate::notify::Kind::Alarm)
                        .await
            {
                let _ = this.update(cx, |view, cx| {
                    view.alarm_notification = Some(id);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Posts the finished countdown's notification once.
    fn post_timer(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            if let Ok(connection) = zbus::Connection::session().await
                && let Ok(id) = crate::notify::post(
                    &connection,
                    "Timer finished",
                    "",
                    crate::notify::Kind::Timer,
                )
                .await
            {
                let _ = this.update(cx, |view, cx| {
                    view.timer_notification = Some(id);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Takes the alarm notification back, if this window posted one.
    fn close_alarm_notification(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.alarm_notification.take() else {
            return;
        };
        cx.spawn(async move |_this, _cx| {
            if let Ok(connection) = zbus::Connection::session().await {
                crate::notify::close(&connection, id).await;
            }
        })
        .detach();
    }

    /// A short note in place of the alarm: the snooze is visible, not just
    /// the alarm going quiet.
    fn note(&self, summary: &'static str, body: &'static str, cx: &mut Context<Self>) {
        cx.spawn(async move |_this, _cx| {
            if let Ok(connection) = zbus::Connection::session().await {
                let _ = crate::notify::post_note(&connection, summary, body).await;
            }
        })
        .detach();
    }

    fn take_look(&mut self, look: Look, cx: &mut Context<Self>) {
        self.font = gpui::font(look.font_family(&cx.text_system().all_font_names()));
        if let Some(label) = &self.label {
            label.update(cx, |label, cx| label.restyle(&look, cx));
        }
        self.look = look;
        cx.notify();
    }

    /// The clock keeps its own time: a task wakes at the next thing that may
    /// change what is shown and asks for a frame only when it did.
    async fn tick_forever(this: WeakEntity<Self>, cx: &mut AsyncApp) {
        loop {
            let Ok(wait) = this.update(cx, |view, _| view.wait()) else {
                return;
            };
            cx.background_executor().timer(wait).await;
            if this.update(cx, |view, cx| view.tick(cx)).is_err() {
                return;
            }
        }
    }

    /// How long until the next wake-up: the running stopwatch and timer move
    /// at ten frames a second, everything else once a second.
    fn wait(&self) -> Duration {
        if !self.visible {
            return Duration::from_secs(1);
        }
        if self.stopwatch.is_running() || self.countdown.is_running() {
            Duration::from_millis(100)
        } else {
            Duration::from_secs(1)
        }
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        let now = Zoned::now();
        let instant = Instant::now();
        let mut changed = now.timestamp() != self.now.timestamp();
        self.now = now.clone();
        if self.countdown.is_running() {
            if self.countdown.remaining(instant).is_zero() {
                self.countdown.expire();
            }
            changed = true;
        }
        if self.timer_done() {
            if self.timer_tone_at.is_none() {
                self.timer_tone_at = Some(instant);
                // The alarm's own hold wins when both ring: never release it.
                self.timer_held = self.ringing.is_none();
                if self.timer_held {
                    crate::sound::hold(self.alarm_volume);
                }
                crate::sound::play("Denial", self.alarm_volume);
                crate::sound::vibrate();
                model::clear_timer();
                self.post_timer(cx);
                changed = true;
            } else if self
                .timer_tone_at
                .is_some_and(|at| at.elapsed() >= Duration::from_secs(4))
            {
                self.timer_tone_at = Some(instant);
                crate::sound::play("Denial", self.alarm_volume);
                crate::sound::vibrate();
            }
        }
        if self.stopwatch.is_running() {
            changed = true;
        }
        self.sync_snooze();
        if self.ringing.is_none() {
            if self.snoozed.as_ref().is_some_and(|(_, at)| *at <= now)
                && let Some((alarm, _)) = self.snoozed.take()
            {
                model::clear_snooze();
                crate::sound::hold(self.alarm_volume);
                crate::sound::play(&alarm.sound, self.alarm_volume);
                if alarm.vibrate {
                    crate::sound::vibrate();
                }
                self.tone_at = Some(instant);
                self.post_alarm(&alarm, cx);
                self.ringing = Some(Ringing { alarm });
                self.begin_overlay();
                changed = true;
            } else if let Some(alarm) = self.due_alarm(&now) {
                if alarm.days.is_empty()
                    && let Some(saved) = self.alarms.iter_mut().find(|each| each.id == alarm.id)
                {
                    saved.enabled = false;
                    self.persist();
                }
                crate::sound::hold(self.alarm_volume);
                crate::sound::play(&alarm.sound, self.alarm_volume);
                if alarm.vibrate {
                    crate::sound::vibrate();
                }
                self.tone_at = Some(instant);
                self.post_alarm(&alarm, cx);
                self.ringing = Some(Ringing { alarm });
                self.begin_overlay();
                changed = true;
            }
        }
        // An alarm keeps sounding until it is stopped or snoozed, not once.
        if self.ringing.is_some()
            && self
                .tone_at
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(4))
        {
            self.tone_at = Some(instant);
            if let Some(ringing) = &self.ringing {
                crate::sound::play(&ringing.alarm.sound, self.alarm_volume);
                if ringing.alarm.vibrate {
                    crate::sound::vibrate();
                }
            }
        }
        self.last_check = now;
        if changed && self.visible {
            cx.notify();
        }
    }

    /// The enabled alarm whose next ring fell between the last check and now,
    /// no more than ten minutes late.
    fn due_alarm(&self, now: &Zoned) -> Option<Alarm> {
        let late = now.timestamp().as_second();
        self.alarms
            .iter()
            .filter(|alarm| alarm.enabled)
            .filter_map(|alarm| {
                let at = alarm.next_after(&self.last_check)?;
                (at.timestamp().as_second() <= late
                    && late - at.timestamp().as_second() <= model::LATE_LIMIT)
                    .then_some((at, alarm))
            })
            .min_by_key(|(at, _)| at.clone())
            .map(|(_, alarm)| alarm.clone())
    }

    fn persist(&self) {
        let Some(path) = &self.saved_at else {
            return;
        };
        let saved = Saved {
            alarms: self.alarms.clone(),
            world: self.world.clone(),
            hour24: self.hour24,
            alarm_volume: self.alarm_volume,
        };
        if let Err(error) = model::save(path, &saved) {
            eprintln!("clock: saving {}: {error}", path.display());
        }
    }

    fn back(&mut self, _: &Back, window: &mut Window, cx: &mut Context<Self>) {
        if self.ringing.is_some() {
            self.stop_alarm(cx);
        } else if self.sheet.is_some() {
            self.close_overlay();
            cx.notify();
        } else {
            window.remove_window();
        }
    }

    // === Alarms ===

    fn toggle_alarm(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(alarm) = self.alarms.get_mut(index) else {
            return;
        };
        alarm.enabled = !alarm.enabled;
        let (id, off) = (alarm.id, !alarm.enabled);
        // Off means off: a pending snooze goes with it, in both processes.
        if off
            && self
                .snoozed
                .as_ref()
                .is_some_and(|(snoozed, _)| snoozed.id == id)
        {
            self.snoozed = None;
            model::clear_snooze();
        }
        self.persist();
        cx.notify();
    }

    /// Follows the snooze the window and the daemon share.
    fn sync_snooze(&mut self) {
        let Some(snooze) = model::read_snooze() else {
            self.snoozed = None;
            return;
        };
        let same = self.snoozed.as_ref().is_some_and(|(alarm, at)| {
            alarm.id == snooze.id && at.timestamp().as_second() == snooze.at
        });
        if same {
            return;
        }
        let at = jiff::Timestamp::from_second(snooze.at)
            .ok()
            .map(|at| at.to_zoned(jiff::tz::TimeZone::system()));
        let alarm = self
            .alarms
            .iter()
            .find(|alarm| alarm.id == snooze.id)
            .cloned();
        self.snoozed = alarm.zip(at);
    }

    fn open_alarm(&mut self, editing: Option<usize>, cx: &mut Context<Self>) {
        let alarm = editing
            .and_then(|index| self.alarms.get(index).cloned())
            .unwrap_or_else(|| {
                let next = self
                    .alarms
                    .iter()
                    .map(|alarm| alarm.id + 1)
                    .max()
                    .unwrap_or(1);
                Alarm::new(next, self.now.hour().max(0) as u8, 0)
            });
        let label = cx.new(|cx| TextInput::new(say("Label"), &self.look, 1, cx));
        label.update(cx, |label, cx| label.set_text(alarm.label.clone(), cx));
        self.label = Some(label);
        self.open_sheet(Sheet::Alarm {
            editing: editing.map(|index| self.alarms[index].id),
            hour: alarm.hour,
            minute: alarm.minute,
            days: alarm.days,
            enabled: alarm.enabled,
            sound: alarm.sound,
            vibrate: alarm.vibrate,
        });
        cx.notify();
    }

    fn save_alarm(&mut self, cx: &mut Context<Self>) {
        let Some(Sheet::Alarm {
            editing,
            hour,
            minute,
            days,
            enabled,
            sound,
            vibrate,
        }) = self.sheet.clone()
        else {
            return;
        };
        let label = self
            .label
            .as_ref()
            .map(|label| label.read(cx).text().trim().to_owned())
            .unwrap_or_default();
        if let Some(index) = editing.and_then(|id| self.alarms.iter().position(|a| a.id == id)) {
            let alarm = &mut self.alarms[index];
            (
                alarm.hour,
                alarm.minute,
                alarm.days,
                alarm.enabled,
                alarm.label,
                alarm.sound,
                alarm.vibrate,
            ) = (hour, minute, days, enabled, label, sound, vibrate);
        } else if self.alarms.len() < model::ALARM_LIMIT {
            let id = self
                .alarms
                .iter()
                .map(|alarm| alarm.id + 1)
                .max()
                .unwrap_or(1);
            self.alarms.push(Alarm {
                id,
                hour,
                minute,
                days,
                enabled,
                label,
                sound,
                vibrate,
            });
        }
        self.alarms.sort_by_key(|alarm| (alarm.hour, alarm.minute));
        self.persist();
        self.close_overlay();
        cx.notify();
    }

    fn delete_alarm(&mut self, cx: &mut Context<Self>) {
        if let Some(Sheet::Alarm {
            editing: Some(id), ..
        }) = &self.sheet
        {
            let id = *id;
            self.alarms.retain(|alarm| alarm.id != id);
            self.persist();
            self.close_overlay();
        }
        cx.notify();
    }

    fn stop_alarm(&mut self, cx: &mut Context<Self>) {
        self.close_alarm_notification(cx);
        self.close_overlay();
        cx.notify();
    }

    fn snooze_alarm(&mut self, cx: &mut Context<Self>) {
        if let Some(ringing) = self.ringing.clone() {
            let at = self
                .now
                .checked_add(jiff::Span::new().seconds(SNOOZE as i64))
                .unwrap_or_else(|_| self.now.clone());
            // A once alarm was retired when it rang; a snooze puts it back on,
            // so its row stays active while it waits.
            if ringing.alarm.days.is_empty()
                && let Some(entry) = self
                    .alarms
                    .iter_mut()
                    .find(|each| each.id == ringing.alarm.id)
            {
                entry.enabled = true;
                self.persist();
            }
            model::write_snooze(model::Snooze {
                id: ringing.alarm.id,
                at: at.timestamp().as_second(),
            });
            self.snoozed = Some((ringing.alarm, at));
            self.close_alarm_notification(cx);
            self.note("Alarm snoozed", "Rings again in 5 minutes", cx);
            self.close_overlay();
        }
        cx.notify();
    }

    // === World clocks ===

    fn add_zone(&mut self, zone: &str, cx: &mut Context<Self>) {
        if self.world.len() < model::WORLD_LIMIT && !self.world.iter().any(|each| each == zone) {
            self.world.push(zone.to_owned());
            self.persist();
        }
        self.close_overlay();
        cx.notify();
    }

    fn remove_zone(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.world.len() {
            self.world.remove(index);
            self.persist();
            cx.notify();
        }
    }

    // === Timer ===

    fn set_timer(&mut self, minutes: u64, cx: &mut Context<Self>) {
        self.stop_timer_ring(cx);
        self.countdown.set(Duration::from_secs(minutes * 60));
        cx.notify();
    }

    fn toggle_timer(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        if self.countdown.is_running() {
            self.countdown.pause(now);
            model::clear_timer();
        } else {
            self.countdown.start(now);
            self.share_timer();
        }
        cx.notify();
    }

    fn reset_timer(&mut self, cx: &mut Context<Self>) {
        self.stop_timer_ring(cx);
        self.countdown.reset();
        cx.notify();
    }

    fn more_minute(&mut self, cx: &mut Context<Self>) {
        self.countdown.add(Duration::from_secs(60));
        if self.countdown.is_running() {
            self.share_timer();
        }
        cx.notify();
    }

    /// Publishes the running countdown so the alarm daemon can ring it with
    /// the window closed.
    fn share_timer(&self) {
        let left = self.countdown.remaining(Instant::now()).as_secs();
        if left == 0 {
            return;
        }
        model::write_timer(model::TimerRun {
            at: self.now.timestamp().as_second() + left as i64,
            length: self.countdown.length().as_secs() as i64,
            sound: "Denial".to_owned(),
            vibrate: true,
        });
    }

    /// Ends a finished countdown's ring: the tone, the hold and its note.
    fn stop_timer_ring(&mut self, cx: &mut Context<Self>) {
        if !self.timer_done() {
            return;
        }
        self.timer_tone_at = None;
        if self.timer_held {
            self.timer_held = false;
            crate::sound::release();
        }
        self.close_timer_notification(cx);
    }

    fn timer_done(&self) -> bool {
        self.countdown.length() > Duration::ZERO
            && self.countdown.remaining(Instant::now()).is_zero()
    }

    fn close_timer_notification(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.timer_notification.take() else {
            return;
        };
        cx.spawn(async move |_this, _cx| {
            if let Ok(connection) = zbus::Connection::session().await {
                crate::notify::close(&connection, id).await;
            }
        })
        .detach();
    }

    // === Stopwatch ===

    fn toggle_stopwatch(&mut self, cx: &mut Context<Self>) {
        self.stopwatch.toggle(Instant::now());
        cx.notify();
    }

    fn lap(&mut self, cx: &mut Context<Self>) {
        self.stopwatch.lap(Instant::now());
        cx.notify();
    }

    fn reset_stopwatch(&mut self, cx: &mut Context<Self>) {
        self.stopwatch.reset();
        cx.notify();
    }

    fn switch_to(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        let now = Instant::now();
        let from = self.pill_position(now);
        let direction = tab.index() as f32 - self.tab.index() as f32;
        self.tab = tab;
        self.tab_slide = Some(TabSlide {
            from,
            to: tab.index() as f32,
            motion: self.look.tween(motion::SLIDE),
        });
        // The page follows the pill: in from the side it came from.
        self.content_slide = Some((
            if direction > 0.0 { 48.0 } else { -48.0 },
            self.look.tween(motion::SLIDE),
        ));
        cx.notify();
    }

    /// A sideways finger pan switches tabs; a vertical one is the list's.
    ///
    /// Touch pans arrive as `ScrollEvent`s, not mouse moves, and the content's
    /// vertical scroll area leaves the horizontal part to us.
    fn swipe_between_tabs(&mut self, event: &gpui::ScrollEvent, cx: &mut Context<Self>) {
        use gpui::TouchPhase;
        if self.sheet.is_some() || self.ringing.is_some() || !event.delta.precise() {
            return;
        }
        let delta = event.delta.pixel_delta(px(20.));
        match event.touch_phase {
            TouchPhase::Started => {
                self.swipe = gpui::Point::default();
                self.swiping = true;
            }
            TouchPhase::Moved if self.swiping => {
                self.swipe.x += delta.x;
                self.swipe.y += delta.y;
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                let swipe = std::mem::take(&mut self.swipe);
                // One gesture, one tab: the momentum events after the finger
                // lifts carry no new Started, so they are ignored.
                let swiping = std::mem::take(&mut self.swiping);
                if swiping
                    && event.touch_phase == TouchPhase::Ended
                    && swipe.x.abs() > px(64.0)
                    && swipe.x.abs() > swipe.y.abs() * 1.5
                {
                    self.switch_by(if swipe.x < px(0.0) { 1 } else { -1 }, cx);
                }
            }
            TouchPhase::Moved => {}
        }
    }

    /// Switches one tab left or right, for a swipe.
    fn switch_by(&mut self, direction: i32, cx: &mut Context<Self>) {
        let index = (self.tab.index() as i32 + direction).clamp(0, 3) as usize;
        self.switch_to(Tab::ALL[index], cx);
    }

    /// Starts a sheet or the ringing screen sliding in.
    fn begin_overlay(&mut self) {
        self.overlay_motion = Some(self.look.tween(motion::IN));
        self.closing = None;
    }

    /// Starts sliding the sheet out; it stays drawn until the tween ends.
    fn close_overlay(&mut self) {
        if (self.sheet.is_some() || self.ringing.is_some()) && self.closing.is_none() {
            self.closing = Some(self.look.tween(motion::OUT));
        }
    }

    /// 0 as a sheet starts to rise, 1 once it is in place (or the reverse
    /// while it leaves).
    fn overlay_appear(&self, now: Instant) -> f32 {
        if let Some(closing) = self.closing {
            return 1.0 - decelerate(closing.progress(now));
        }
        self.overlay_motion
            .map_or(1.0, |motion| decelerate(motion.progress(now)))
    }

    /// Drops a sheet once its leaving tween is done.
    fn settle_overlay(&mut self, now: Instant) {
        if self.closing.is_some_and(|closing| !closing.running(now)) {
            crate::sound::release();
            self.closing = None;
            self.overlay_motion = None;
            self.sheet = None;
            self.label = None;
            self.ringing = None;
        }
    }

    fn open_sheet(&mut self, sheet: Sheet) {
        self.sheet = Some(sheet);
        self.begin_overlay();
    }

    /// Where the tab bar's pill is: slid to its place, or between two tabs.
    fn pill_position(&self, now: Instant) -> f32 {
        match &self.tab_slide {
            Some(slide) => lerp(slide.from, slide.to, decelerate(slide.motion.progress(now))),
            None => self.tab.index() as f32,
        }
    }

    // === Drawing ===

    fn secondary_color(&self) -> gpui::Hsla {
        solid(self.look.palette.secondary)
    }

    fn secondary(&self, text: impl Into<SharedString>, size: f32) -> Div {
        div()
            .text_size(px(size))
            .text_color(self.secondary_color())
            .child(text.into())
    }

    /// A pill button: accent for the one action, a control fill otherwise.
    fn pill(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        accent: bool,
        cx: &mut Context<Self>,
        on: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let (fill, ink) = if accent {
            (solid(self.look.accent), solid(self.look.on_accent))
        } else {
            (
                control_fill(&self.look),
                solid(self.look.palette.foreground),
            )
        };
        div()
            .id(id)
            .h(px(TOUCH))
            .px(px(20.))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(fill)
            .text_size(px(15.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(ink)
            .cursor_pointer()
            .active(move |button| button.opacity(0.7))
            .on_click(cx.listener(move |this, _, _, cx| {
                on(this, cx);
                cx.notify();
            }))
            .child(label.into())
    }

    fn icon_button(
        &self,
        id: impl Into<ElementId>,
        glyph: Icon,
        cx: &mut Context<Self>,
        on: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let fill = control_fill(&self.look);
        let ink = solid(self.look.palette.foreground);
        div()
            .id(id)
            .size(px(TOUCH))
            .flex_none()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |style| style.bg(fill))
            .active(move |style| style.bg(fill))
            .on_click(cx.listener(move |this, _, _, cx| {
                on(this, cx);
                cx.notify();
            }))
            .child(icon(glyph, px(20.), ink))
    }

    fn toggle(
        &self,
        id: impl Into<ElementId>,
        on: bool,
        cx: &mut Context<Self>,
        flip: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let (track, knob) = if on {
            (solid(self.look.accent), solid(self.look.on_accent))
        } else {
            (control_fill(&self.look), self.secondary_color())
        };
        div()
            .id(id)
            .w(px(45.))
            .h(px(26.))
            .p(px(3.))
            .flex()
            .when(on, |toggle| toggle.justify_end())
            .rounded_full()
            .bg(track)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                flip(this, cx);
                cx.notify();
            }))
            .child(div().size(px(20.)).rounded_full().bg(knob))
    }

    fn section(&self, text: impl Into<SharedString>) -> Div {
        div()
            .px(px(2.))
            .flex()
            .child(chip(&self.look).child(say(text)))
    }

    fn empty(&self, title: &'static str, detail: &'static str) -> Div {
        island(&self.look)
            .p(px(PAD))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(say(title)),
            )
            .child(self.secondary(say(detail), 13.))
    }

    /// A track that fills left to right.
    fn progress(&self, share: f32) -> Div {
        div()
            .h(px(8.))
            .w_full()
            .rounded_full()
            .bg(control_fill(&self.look))
            .child(
                div()
                    .h_full()
                    .rounded_full()
                    .w(relative(share.clamp(0.0, 1.0)))
                    .bg(solid(self.look.accent)),
            )
    }

    fn top_group(&self, cx: &mut Context<Self>) -> Div {
        let actions = match self.tab {
            Tab::Clock => Some(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        self.icon_button("clock-settings", Icon::More, cx, |this, cx| {
                            this.open_sheet(Sheet::Settings);
                            cx.notify();
                        }),
                    )
                    .child(self.icon_button("add-zone", Icon::Plus, cx, |this, cx| {
                        this.open_sheet(Sheet::Zone);
                        cx.notify();
                    })),
            ),
            Tab::Alarms => {
                Some(
                    div().child(self.icon_button("add-alarm", Icon::Plus, cx, |this, cx| {
                        this.open_alarm(None, cx);
                    })),
                )
            }
            Tab::Timer | Tab::Stopwatch => None,
        };
        div()
            .absolute()
            .top(px(self.status_top + INSET))
            .left(px(INSET))
            .right(px(INSET))
            .h(px(GROUP_HEIGHT))
            .child(
                glass_group(&self.look)
                    .size_full()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(16.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(say(self.tab.label())),
                    )
                    .children(actions),
            )
    }

    fn tab_bar(&self, cx: &mut Context<Self>) -> Div {
        let now = Instant::now();
        let pill = self.pill_position(now);
        let tabs = Tab::ALL.into_iter().enumerate().map(|(index, tab)| {
            let selected = self.tab == tab;
            let glyph = match tab {
                Tab::Clock => Icon::Recent,
                Tab::Alarms => Icon::Bell,
                Tab::Timer => Icon::Timer,
                Tab::Stopwatch => Icon::Progress,
            };
            // The icon takes the pill's ink as the pill comes over it.
            let under = (1.0 - (pill - index as f32).abs()).clamp(0.0, 1.0);
            let ink = solid(lerp_rgb(
                self.look.palette.secondary,
                self.look.on_accent,
                under,
            ));
            let label_ink = if selected {
                solid(self.look.palette.foreground)
            } else {
                self.secondary_color()
            };
            div()
                .id(tab.label())
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .pt(px(PILL_TOP))
                .gap(px(2.))
                .text_size(px(11.))
                .font_weight(if selected {
                    FontWeight::BOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(label_ink)
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.switch_to(tab, cx);
                }))
                .child(
                    div()
                        .h(px(PILL_HEIGHT))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon(glyph, px(20.), ink)),
                )
                .child(say(tab.label()))
        });
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .occlude()
            .backdrop_blur(px(denial_look::floating::BACKDROP_BLUR))
            .bg(bar_fill(&self.look))
            .border_t(px(denial_look::floating::EDGE_WIDTH))
            .border_color(solid(self.look.palette.foreground).opacity(self.look.palette.edge_alpha))
            .pb(px(GESTURE_INSET))
            .child(
                div()
                    .h(px(TAB_BAR))
                    .relative()
                    .flex()
                    .child(
                        div()
                            .absolute()
                            .top(px(PILL_TOP))
                            // Four equal cells: the pill's middle is the middle
                            // of its tab, without knowing the width.
                            .left(relative((pill + 0.5) / 4.0))
                            .ml(px(-PILL_WIDTH / 2.0))
                            .w(px(PILL_WIDTH))
                            .h(px(PILL_HEIGHT))
                            .rounded_full()
                            .bg(solid(self.look.accent)),
                    )
                    .children(tabs),
            )
    }

    fn content(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let (offset, alpha) = match &self.content_slide {
            Some((from, motion)) => {
                let progress = decelerate(motion.progress(Instant::now()));
                (from * (1.0 - progress), progress)
            }
            None => (0.0, 1.0),
        };
        let rows: Vec<AnyElement> = match self.tab {
            Tab::Clock => self.clock_screen(cx),
            Tab::Alarms => self.alarms_screen(cx),
            Tab::Timer => self.timer_screen(cx),
            Tab::Stopwatch => self.stopwatch_screen(cx),
        };
        div()
            .id("content")
            .size_full()
            .relative()
            .left(px(offset))
            .opacity(alpha)
            .track_scroll(&self.scrolls[self.tab.index()])
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .px(px(CONTENT_EDGE))
            .pt(px(self.status_top + INSET + content_top()))
            .pb(px(content_bottom(0.0, TAB_BAR, 0.0)))
            .flex()
            .flex_col()
            .gap(px(ISLAND_GAP))
            .children(rows)
    }

    fn clock_screen(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let dt = self.now.datetime();
        let zone = self
            .now
            .time_zone()
            .iana_name()
            .map(str::to_owned)
            .unwrap_or_else(|| "Local".to_owned());
        let date = format!(
            "{}, {} {}",
            weekday_name(dt.date().weekday()),
            month_name(dt.date().month()),
            dt.date().day()
        );
        let (shown_hour, suffix) = model::clock_parts(dt.hour().max(0) as u8, self.hour24);
        let time = if self.hour24 {
            format!("{shown_hour:02}:{:02}", dt.minute())
        } else {
            format!("{shown_hour}:{:02}", dt.minute())
        };
        let hero = island(&self.look)
            .p(px(20.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(72.))
                            .line_height(relative(0.95))
                            .font_weight(FontWeight::LIGHT)
                            .child(time),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_start()
                            .pb(px(6.))
                            .gap(px(1.))
                            .when(!suffix.is_empty(), |column| column.child(say(suffix)))
                            .child(self.secondary(format!("{:02}s", dt.second()), 13.)),
                    ),
            )
            .child(self.secondary(date, 15.))
            .child(chip(&self.look).child(say(zone)));
        let mut rows = vec![hero, self.section("World clock")];
        if self.world.is_empty() {
            rows.push(self.empty("No world clocks", "Add a city with +."));
        }
        for (index, zone) in self.world.iter().enumerate() {
            rows.push(self.world_row(index, zone, cx));
        }
        rows.into_iter()
            .map(IntoElement::into_any_element)
            .collect()
    }

    fn world_row(&self, index: usize, zone: &str, cx: &mut Context<Self>) -> Div {
        let zoned = model::zone_now(zone, &self.now);
        let time = zoned
            .as_ref()
            .map(|zoned| {
                model::format_clock(
                    zoned.datetime().hour().max(0) as u8,
                    zoned.datetime().minute().max(0) as u8,
                    self.hour24,
                )
            })
            .unwrap_or_else(|| "--:--".to_owned());
        let detail = zoned.as_ref().map_or_else(
            || "Unknown zone".to_owned(),
            |zoned| {
                let day = model::day_offset(&self.now, zoned);
                let day = match day {
                    1 => " · tomorrow".to_owned(),
                    -1 => " · yesterday".to_owned(),
                    0 => String::new(),
                    day => format!(" · {day:+} days"),
                };
                format!("{}{day}", zoned.offset())
            },
        );
        island(&self.look)
            .p(px(PAD))
            .flex()
            .items_center()
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(model::city(zone)),
                    )
                    .child(self.secondary(detail, 12.)),
            )
            .child(
                div()
                    .text_size(px(28.))
                    .font_weight(FontWeight::LIGHT)
                    .child(time),
            )
            .child(
                self.icon_button(("remove-zone", index), Icon::Close, cx, move |this, cx| {
                    this.remove_zone(index, cx);
                }),
            )
    }

    fn alarms_screen(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        if let Some((_, at)) = &self.snoozed
            && *at > self.now
        {
            let left =
                (at.timestamp().as_second() - self.now.timestamp().as_second()).max(0) as u64;
            rows.push(
                chip(&self.look)
                    .id("snooze-chip")
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.snoozed = None;
                        model::clear_snooze();
                        cx.notify();
                    }))
                    .child(say(format!(
                        "Snoozed · rings in {}",
                        model::format_countdown(Duration::from_secs(left))
                    )))
                    .into_any_element(),
            );
        }
        if self.alarms.is_empty() {
            rows.push(
                self.empty(
                    "No alarms",
                    "Add one with +; a phone alarm rings while Clock is open.",
                )
                .into_any_element(),
            );
            return rows;
        }
        rows.extend(
            self.alarms
                .iter()
                .enumerate()
                .map(|(index, alarm)| self.alarm_row(index, alarm, cx).into_any_element()),
        );
        rows
    }

    fn alarm_row(&self, index: usize, alarm: &Alarm, cx: &mut Context<Self>) -> Stateful<Div> {
        let snoozed = self
            .snoozed
            .as_ref()
            .filter(|(snoozed, at)| snoozed.id == alarm.id && *at > self.now);
        let next = alarm.enabled.then(|| alarm.next_after(&self.now)).flatten();
        let detail = match snoozed {
            Some((_, at)) => {
                let left =
                    (at.timestamp().as_second() - self.now.timestamp().as_second()).max(0) as u64;
                format!(
                    "Snoozed · rings in {}",
                    model::format_countdown(Duration::from_secs(left))
                )
            }
            None => match next {
                Some(at) => format!(
                    "{} · {}",
                    alarm.days.summary(),
                    when(&self.now, &at, self.hour24)
                ),
                None => alarm.days.summary(),
            },
        };
        let detail_color = if snoozed.is_some() {
            solid(self.look.accent)
        } else {
            self.secondary_color()
        };
        let on = alarm.enabled || snoozed.is_some();
        let ink = if alarm.enabled {
            solid(self.look.palette.foreground)
        } else {
            self.secondary_color()
        };
        island(&self.look)
            .id(("alarm", index))
            .p(px(PAD))
            .flex()
            .items_center()
            .gap(px(12.))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.open_alarm(Some(index), cx)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(30.))
                            .font_weight(FontWeight::LIGHT)
                            .text_color(ink)
                            .child(alarm.time_label(self.hour24)),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(detail_color)
                            .child(detail),
                    ),
            )
            .child(self.toggle(("alarm-on", index), on, cx, move |this, cx| {
                this.toggle_alarm(index, cx);
            }))
            .child(icon(Icon::Chevron, px(16.), self.secondary_color()))
    }

    fn timer_screen(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let now = Instant::now();
        let left = self.countdown.remaining(now);
        let running = self.countdown.is_running();
        let started = !self.countdown.length().is_zero();
        let progress = self.countdown.progress(now);
        let main = island(&self.look)
            .p(px(20.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(16.))
            .child(
                div()
                    .text_size(px(64.))
                    .line_height(relative(1.0))
                    .font_weight(FontWeight::LIGHT)
                    .child(model::format_countdown(left)),
            )
            .child(self.progress(progress))
            .child(
                div()
                    .flex()
                    .gap(px(10.))
                    .child(self.pill("timer-reset", "Reset", false, cx, |this, cx| {
                        this.reset_timer(cx);
                    }))
                    .child(self.pill(
                        "timer-run",
                        if running { "Pause" } else { "Start" },
                        true,
                        cx,
                        |this, cx| this.toggle_timer(cx),
                    ))
                    .child(self.pill("timer-minute", "+1 min", false, cx, |this, cx| {
                        this.more_minute(cx);
                    })),
            )
            .child(self.secondary(
                if !started {
                    "Pick a length below."
                } else if left.is_zero() {
                    "Time's up."
                } else {
                    ""
                },
                13.,
            ));
        let presets = [1_u64, 3, 5, 10, 15, 30, 60]
            .into_iter()
            .map(|minutes| {
                chip(&self.look)
                    .id(("preset", minutes as usize))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.set_timer(minutes, cx)))
                    .child(say(format!("{minutes} min")))
            })
            .collect::<Vec<_>>();
        vec![
            main.into_any_element(),
            self.section("Presets").into_any_element(),
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .children(presets)
                .into_any_element(),
        ]
    }

    fn stopwatch_screen(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let now = Instant::now();
        let elapsed = self.stopwatch.elapsed(now);
        let running = self.stopwatch.is_running();
        let main = island(&self.look)
            .p(px(20.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(16.))
            .child(
                div()
                    .text_size(px(56.))
                    .line_height(relative(1.0))
                    .font_weight(FontWeight::LIGHT)
                    .child(model::format_stopwatch(elapsed)),
            )
            .child(
                div()
                    .flex()
                    .gap(px(10.))
                    .child(self.pill(
                        "watch-lap",
                        if running { "Lap" } else { "Reset" },
                        false,
                        cx,
                        move |this, cx| {
                            if running {
                                this.lap(cx);
                            } else {
                                this.reset_stopwatch(cx);
                            }
                        },
                    ))
                    .child(self.pill(
                        "watch-run",
                        if running { "Stop" } else { "Start" },
                        true,
                        cx,
                        |this, cx| this.toggle_stopwatch(cx),
                    )),
            );
        let mut rows = vec![main.into_any_element()];
        if !self.stopwatch.laps().is_empty() {
            rows.push(self.section("Laps").into_any_element());
            let count = self.stopwatch.laps().len();
            let mut previous = Duration::ZERO;
            for (index, lap) in self.stopwatch.laps().iter().enumerate() {
                let split = *lap - previous;
                previous = *lap;
                rows.push(
                    island(&self.look)
                        .px(px(PAD))
                        .h(px(TOUCH))
                        .flex()
                        .items_center()
                        .child(self.secondary(format!("Lap {}", count - index), 13.))
                        .child(div().flex_1())
                        .child(
                            div()
                                .text_size(px(15.))
                                .child(model::format_stopwatch(*lap)),
                        )
                        .child(div().w(px(78.)).text_align(gpui::TextAlign::Right).child(
                            self.secondary(format!("+{}", model::format_stopwatch(split)), 13.),
                        ))
                        .into_any_element(),
                );
            }
        }
        rows.into_iter().map(|row| row.into_any_element()).collect()
    }

    fn sheet(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(ringing) = &self.ringing {
            return Some(self.ring_sheet(ringing, cx).into_any_element());
        }
        match &self.sheet {
            Some(Sheet::Alarm {
                editing,
                hour,
                minute,
                days,
                enabled,
                sound,
                vibrate,
            }) => Some(
                self.alarm_sheet(
                    *editing, *hour, *minute, *days, *enabled, sound, *vibrate, cx,
                )
                .into_any_element(),
            ),
            Some(Sheet::Zone) => Some(self.zone_sheet(cx).into_any_element()),
            Some(Sheet::Settings) => Some(self.settings_sheet(cx).into_any_element()),
            None => None,
        }
    }

    fn modal(
        &self,
        dim: f32,
        sheet: impl IntoElement,
        id: &'static str,
        cx: &mut Context<Self>,
        closes: bool,
    ) -> Stateful<Div> {
        let appear = self.overlay_appear(Instant::now());
        let mut layer = denial_look_gpui::modal_layer(dim * appear)
            .id((id, 0_usize))
            .flex()
            .flex_col()
            .justify_end();
        if closes {
            // Outside is the way back, as on any phone sheet.
            layer = layer.on_click(cx.listener(|this, _, _, cx| {
                this.close_overlay();
                cx.notify();
            }));
        }
        div().id(id).absolute().inset_0().child(
            layer.child(
                div()
                    .relative()
                    .top(px(motion::BOTTOM_TRAVEL * (1.0 - appear)))
                    .opacity(appear)
                    .child(sheet),
            ),
        )
    }

    /// One +/- button of the alarm time.
    fn step_button(
        &self,
        id: &'static str,
        glyph: Icon,
        up: bool,
        hour: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let fill = control_fill(&self.look);
        let ink = solid(self.look.palette.foreground);
        div()
            .id(id)
            .size(px(TOUCH))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |style| style.bg(fill))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(Sheet::Alarm {
                    hour: h, minute: m, ..
                }) = &mut this.sheet
                {
                    let (value, max) = if hour { (h, 24u8) } else { (m, 60u8) };
                    *value = if up {
                        (*value + 1) % max
                    } else {
                        (*value + max - 1) % max
                    };
                }
                cx.notify();
            }))
            .child(icon(glyph, px(18.), ink))
    }

    /// One column of the alarm time: up, the number, down.
    fn stepper(&self, hour: bool, value: u8, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(4.))
            .child(self.step_button(
                if hour { "hour-up" } else { "minute-up" },
                Icon::Plus,
                true,
                hour,
                cx,
            ))
            .child({
                let (shown, _) = model::clock_parts(value, self.hour24);
                let text = if hour && !self.hour24 {
                    shown.to_string()
                } else {
                    format!("{value:02}")
                };
                div()
                    .text_size(px(44.))
                    .font_weight(FontWeight::LIGHT)
                    .child(text)
            })
            .child(self.step_button(
                if hour { "hour-down" } else { "minute-down" },
                Icon::Minus,
                false,
                hour,
                cx,
            ))
    }

    #[allow(clippy::too_many_arguments)]
    fn alarm_sheet(
        &self,
        editing: Option<u64>,
        hour: u8,
        minute: u8,
        days: Days,
        enabled: bool,
        sound: &str,
        vibrate: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let days_row: Vec<AnyElement> = [
            Weekday::Monday,
            Weekday::Tuesday,
            Weekday::Wednesday,
            Weekday::Thursday,
            Weekday::Friday,
            Weekday::Saturday,
            Weekday::Sunday,
        ]
        .into_iter()
        .map(|day| {
            let on = days.bits(day);
            div()
                .id(format!("day-{day:?}"))
                .size(px(38.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .when(on, |cell| {
                    cell.bg(solid(self.look.accent))
                        .text_color(solid(self.look.on_accent))
                })
                .when(!on, |cell| {
                    cell.bg(control_fill(&self.look))
                        .text_color(solid(self.look.palette.foreground))
                })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(Sheet::Alarm { days, .. }) = &mut this.sheet {
                        *days = days.toggle(day);
                    }
                    cx.notify();
                }))
                .child(day_name(day))
                .into_any_element()
        })
        .collect();
        let body = modal_sheet_body(&self.look)
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(
                div()
                    .flex()
                    .justify_center()
                    .child(self.secondary("Alarm", 16.)),
            )
            .child(
                div()
                    .flex()
                    .justify_center()
                    .items_center()
                    .gap(px(8.))
                    .child(self.stepper(true, hour, cx))
                    .child({
                        let (_, suffix) = model::clock_parts(hour, self.hour24);
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .pt(px(22.))
                            .child(
                                div()
                                    .text_size(px(44.))
                                    .font_weight(FontWeight::LIGHT)
                                    .child(":"),
                            )
                            .when(!suffix.is_empty(), |column| {
                                column.child(
                                    div()
                                        .id("meridiem")
                                        .px(px(6.))
                                        .h(px(22.))
                                        .rounded_full()
                                        .flex()
                                        .items_center()
                                        .cursor_pointer()
                                        .bg(control_fill(&self.look))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(Sheet::Alarm { hour, .. }) = &mut this.sheet
                                            {
                                                *hour = (*hour + 12) % 24;
                                            }
                                            cx.notify();
                                        }))
                                        .child(say(suffix)),
                                )
                            })
                    })
                    .child(self.stepper(false, minute, cx)),
            )
            .child(div().flex().justify_center().gap(px(6.)).children(days_row))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(div().flex_1().child(self.secondary("Ring", 15.)))
                    .child(self.toggle("alarm-enabled", enabled, cx, |this, cx| {
                        if let Some(Sheet::Alarm { enabled, .. }) = &mut this.sheet {
                            *enabled = !*enabled;
                        }
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(div().flex_1().child(self.secondary("Vibrate", 15.)))
                    .child(self.toggle("alarm-vibrate", vibrate, cx, |this, cx| {
                        if let Some(Sheet::Alarm { vibrate, .. }) = &mut this.sheet {
                            *vibrate = !*vibrate;
                        }
                        cx.notify();
                    })),
            )
            .child({
                let volume = self.alarm_volume;
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(self.secondary("Sound", 15.))
                    .child(div().flex().flex_wrap().gap(px(8.)).children(
                        crate::sound::SOUNDS.into_iter().map(|tone| {
                            let on = sound == tone;
                            div()
                                .id(tone)
                                .px(px(14.))
                                .h(px(38.))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .when(on, |chip| {
                                    chip.bg(solid(self.look.accent))
                                        .text_color(solid(self.look.on_accent))
                                })
                                .when(!on, |chip| {
                                    chip.bg(control_fill(&self.look))
                                        .text_color(solid(self.look.palette.foreground))
                                })
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(Sheet::Alarm { sound, .. }) = &mut this.sheet {
                                        *sound = tone.to_owned();
                                    }
                                    crate::sound::play(tone, volume);
                                    cx.notify();
                                }))
                                .child(say(tone))
                        }),
                    ))
            })
            .children(self.label.as_ref().map(|label| {
                island_run(&self.look)
                    .px(px(12.))
                    .h(px(TOUCH))
                    .flex()
                    .items_center()
                    .child(label.clone())
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .when(editing.is_some(), |row| {
                        row.child(
                            self.icon_button("alarm-delete", Icon::Delete, cx, |this, cx| {
                                this.delete_alarm(cx);
                            }),
                        )
                    })
                    .child(div().flex_1())
                    .child(self.pill("alarm-cancel", "Cancel", false, cx, |this, cx| {
                        this.close_overlay();
                        cx.notify();
                    }))
                    .child(self.pill("alarm-save", "Save", true, cx, |this, cx| {
                        this.save_alarm(cx);
                    })),
            );
        self.modal(
            denial_look::motion::DIM_ALPHA,
            body,
            "alarm-sheet",
            cx,
            true,
        )
    }

    fn set_alarm_volume(&mut self, volume: u8, save: bool, cx: &mut Context<Self>) {
        let volume = volume.min(100);
        let changed = self.alarm_volume != volume;
        self.alarm_volume = volume;
        if save {
            self.persist();
        }
        if changed {
            cx.notify();
        }
    }

    /// The alarm's stream volume, dragged by finger or mouse.
    fn volume_slider(&self, cx: &mut Context<Self>) -> Div {
        let level = f32::from(self.alarm_volume) / 100.0;
        let radius = denial_look_gpui::control_radius(&self.look);
        let top = (TOUCH - 8.0) / 2.0;
        let view = cx.weak_entity();
        div()
            .relative()
            .h(px(TOUCH))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(top))
                    .h(px(8.0))
                    .rounded(radius)
                    .bg(control_fill(&self.look)),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top(px(top))
                    .h(px(8.0))
                    .w(relative(level))
                    .rounded(radius)
                    .bg(solid(self.look.accent)),
            )
            .child(
                div()
                    .absolute()
                    .top(px((TOUCH - 24.0) / 2.0))
                    .left(relative(level))
                    .ml(px(-12.0))
                    .size(px(24.0))
                    .rounded_full()
                    .bg(solid(self.look.palette.foreground)),
            )
            .child(div().absolute().inset_0().child(gpui::canvas(
                |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
                move |bounds, hitbox, window, _| {
                    let (left, width) = (bounds.left(), bounds.size.width);
                    let level_at = move |x: gpui::Pixels| ((x - left) / width).clamp(0.0, 1.0);
                    let touch_view = view.clone();
                    let touch_hitbox = hitbox.clone();
                    window.on_mouse_event(
                        move |event: &gpui::TouchDragEvent, phase, window, cx| {
                            if phase != gpui::DispatchPhase::Bubble {
                                return;
                            }
                            if event.phase == gpui::TouchPhase::Started
                                && !touch_hitbox.is_hovered(window)
                            {
                                return;
                            }
                            let done = matches!(
                                event.phase,
                                gpui::TouchPhase::Ended | gpui::TouchPhase::Cancelled
                            );
                            let volume = (level_at(event.position.x) * 100.0).round() as u8;
                            let _ = touch_view.update(cx, |this, cx| {
                                this.set_alarm_volume(volume, done, cx);
                            });
                        },
                    );
                    let down_view = view.clone();
                    window.on_mouse_event(move |event: &gpui::MouseDownEvent, phase, _, cx| {
                        if phase != gpui::DispatchPhase::Bubble {
                            return;
                        }
                        let volume = (level_at(event.position.x) * 100.0).round() as u8;
                        let _ = down_view.update(cx, |this, cx| {
                            this.set_alarm_volume(volume, false, cx);
                        });
                    });
                    let move_view = view.clone();
                    window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, _, cx| {
                        if phase != gpui::DispatchPhase::Bubble
                            || event.pressed_button != Some(gpui::MouseButton::Left)
                        {
                            return;
                        }
                        let volume = (level_at(event.position.x) * 100.0).round() as u8;
                        let _ = move_view.update(cx, |this, cx| {
                            this.set_alarm_volume(volume, false, cx);
                        });
                    });
                    let up_view = view.clone();
                    window.on_mouse_event(move |_: &gpui::MouseUpEvent, phase, _, cx| {
                        if phase == gpui::DispatchPhase::Bubble {
                            let _ = up_view.update(cx, |this, cx| {
                                this.persist();
                                cx.notify();
                            });
                        }
                    });
                },
            )))
    }

    fn settings_sheet(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let preview = model::format_clock(
            self.now.hour().max(0) as u8,
            self.now.minute().max(0) as u8,
            self.hour24,
        );
        let body = modal_sheet_body(&self.look)
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(div().flex_1().child(self.secondary("24-hour time", 15.)))
                    .child(self.toggle("hour-format", self.hour24, cx, |this, cx| {
                        this.hour24 = !this.hour24;
                        this.persist();
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(div().flex_1().child(self.secondary("Shown as", 15.)))
                    .child(chip(&self.look).child(say(preview))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(div().flex_1().child(self.secondary("Alarm volume", 15.)))
                            .child(chip(&self.look).child(say(format!("{}%", self.alarm_volume)))),
                    )
                    .child(self.volume_slider(cx)),
            )
            .child(div().flex().child(div().flex_1()).child(self.pill(
                "settings-done",
                "Done",
                true,
                cx,
                |this, cx| {
                    this.close_overlay();
                    cx.notify();
                },
            )));
        self.modal(
            denial_look::motion::DIM_ALPHA,
            body,
            "settings-sheet",
            cx,
            true,
        )
    }

    fn zone_sheet(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let rows = model::ZONES
            .iter()
            .enumerate()
            .map(|(index, (city, zone))| {
                let added = self.world.iter().any(|each| each == zone);
                let time = model::zone_now(zone, &self.now)
                    .map(|zoned| {
                        model::format_clock(
                            zoned.datetime().hour().max(0) as u8,
                            zoned.datetime().minute().max(0) as u8,
                            self.hour24,
                        )
                    })
                    .unwrap_or_else(|| "--:--".to_owned());
                div()
                    .id(("zone", index))
                    .h(px(TOUCH))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .rounded(px(10.))
                    .when(!added, |row| {
                        row.cursor_pointer()
                            .hover(|style| style.bg(control_fill(&self.look)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.add_zone(zone, cx);
                            }))
                    })
                    .when(added, |row| row.opacity(0.45))
                    .child(div().flex_1().child(say(*city)))
                    .child(self.secondary(time, 13.))
                    .when(added, |row| {
                        row.child(icon(Icon::Delivered, px(16.), solid(self.look.accent)))
                    })
            })
            .collect::<Vec<_>>();
        let body = modal_sheet_body(&self.look)
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(say("Add a city")),
                    )
                    .child(self.icon_button("zone-close", Icon::Close, cx, |this, cx| {
                        this.close_overlay();
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("zones")
                    .max_h(px(460.))
                    .overflow_y_scroll()
                    .restrict_scroll_to_axis()
                    .children(rows),
            );
        self.modal(denial_look::motion::DIM_ALPHA, body, "zone-sheet", cx, true)
    }

    fn ring_sheet(&self, ringing: &Ringing, cx: &mut Context<Self>) -> Stateful<Div> {
        let body = modal_sheet_body(&self.look)
            .flex()
            .flex_col()
            .items_center()
            .gap(px(16.))
            .child(chip(&self.look).child(say("Alarm")))
            .child(
                div()
                    .text_size(px(56.))
                    .font_weight(FontWeight::LIGHT)
                    .child(ringing.alarm.time_label(self.hour24)),
            )
            .when(!ringing.alarm.label.is_empty(), |sheet| {
                sheet.child(self.secondary(ringing.alarm.label.clone(), 15.))
            })
            .child(
                div()
                    .flex()
                    .gap(px(10.))
                    .child(self.pill("alarm-snooze", "Snooze", false, cx, |this, cx| {
                        this.snooze_alarm(cx);
                    }))
                    .child(self.pill("alarm-stop", "Stop", true, cx, |this, cx| {
                        this.stop_alarm(cx);
                    })),
            );
        self.modal(0.45, body, "ringing-sheet", cx, false)
    }
}

impl Render for Clock {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The tab pill and a sheet sliding in or out are what move between ticks.
        let now = Instant::now();
        self.settle_overlay(now);
        if self
            .tab_slide
            .as_ref()
            .is_some_and(|slide| slide.motion.running(now))
            || self
                .overlay_motion
                .is_some_and(|motion| motion.running(now))
            || self
                .content_slide
                .as_ref()
                .is_some_and(|(_, motion)| motion.running(now))
            || self.closing.is_some_and(|closing| closing.running(now))
        {
            window.request_animation_frame();
        }
        div()
            .size_full()
            .relative()
            .key_context("Clock")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::back))
            .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _, cx| {
                this.swipe_between_tabs(event, cx);
            }))
            .bg(backing(&self.look))
            .font(self.font.clone())
            .text_color(solid(self.look.palette.foreground))
            .child(self.content(cx))
            .child(self.top_group(cx))
            .child(self.tab_bar(cx))
            .children(self.sheet(cx))
    }
}

/// A bottom sheet's surface with the gesture zone kept clear.
fn modal_sheet_body(look: &Look) -> Stateful<Div> {
    denial_look_gpui::modal_sheet(look)
        .id("sheet-body")
        .px(px(INSET))
        .pt(px(18.))
        .pb(px(GESTURE_INSET + INSET))
        .on_click(|_, _, cx| cx.stop_propagation())
}

fn weekday_name(day: Weekday) -> &'static str {
    match day {
        Weekday::Monday => "Monday",
        Weekday::Tuesday => "Tuesday",
        Weekday::Wednesday => "Wednesday",
        Weekday::Thursday => "Thursday",
        Weekday::Friday => "Friday",
        Weekday::Saturday => "Saturday",
        Weekday::Sunday => "Sunday",
    }
}

fn day_name(day: Weekday) -> &'static str {
    match day {
        Weekday::Monday => "M",
        Weekday::Tuesday => "T",
        Weekday::Wednesday => "W",
        Weekday::Thursday => "T",
        Weekday::Friday => "F",
        Weekday::Saturday => "S",
        Weekday::Sunday => "S",
    }
}

fn month_name(month: i8) -> &'static str {
    const NAMES: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    NAMES
        .get((month - 1).clamp(0, 11) as usize)
        .copied()
        .unwrap_or("")
}

/// "Today, 07:30", "Tomorrow, 07:30" or "Monday, 07:30".
fn when(now: &Zoned, at: &Zoned, hour24: bool) -> String {
    let days = at
        .date()
        .since(now.date())
        .map(|span| span.get_days())
        .unwrap_or(0);
    let day = match days {
        0 => "Today".to_owned(),
        1 => "Tomorrow".to_owned(),
        day => weekday_name(
            now.date()
                .checked_add(jiff::Span::new().days(i64::from(day)))
                .map(|date| date.weekday())
                .unwrap_or(now.date().weekday()),
        )
        .to_owned(),
    };
    format!(
        "{day}, {}",
        model::format_clock(
            at.datetime().hour().max(0) as u8,
            at.datetime().minute().max(0) as u8,
            hour24,
        )
    )
}
