# Clockwork

A clock for Linux phones, in Rust with GPUI: the local time, world clocks,
alarms that keep ringing while the app is closed, a countdown and a stopwatch.
It is made for touch and styled with the Denial UI toolkit's mobile materials
(islands, glass groups and chips), so it sits naturally in a phone shell.

| Screen | What it does |
|---|---|
| Clock | The local time and date, then a row per world clock, added from 31 cities. |
| Alarms | One row per alarm: time, repeat, next ring. The switch turns it on, the row opens the editor (time steppers, repeat days, label, tone, vibrate, delete). A ringing alarm shows a sheet with Stop and Snooze, and posts a notification with the same choices. |
| Timer | Presets from a minute to an hour, start/pause, reset and +1 min, with a progress bar. It keeps running when the window closes and rings through the background daemon. |
| Stopwatch | Start/stop, laps newest first (up to 100), reset. |

Alarms, world clocks, the 12/24-hour choice and the alarm volume are saved in
`$XDG_CONFIG_HOME/clockwork/clock.json` after every change, and an older
`denial/clock.json` is taken over the first time. The window follows the
appearance settings of the running shell live.

A small daemon (`clockwork --daemon`, installed as `clockwork-alarmd.service`)
rings alarms and a running countdown while the window is closed, raising every
connected output (the phone speaker, Bluetooth earbuds, HDMI) to the alarm
volume and putting it back afterwards. It also registers as a UnifiedPush
connector with `phonewave-pushd`, so push messages for the app arrive as
notifications; the endpoint is kept in `$XDG_CONFIG_HOME/clockwork/clock-push.json`.

## Screenshots

| Clock | Alarms | Timer | Stopwatch |
|---|---|---|---|
| ![The Clock tab](docs/screenshots/clock.png) | ![The Alarms tab](docs/screenshots/alarms.png) | ![The Timer tab](docs/screenshots/timer.png) | ![The Stopwatch tab](docs/screenshots/stopwatch.png) |

The window takes `--tab clock|alarms|timer|stopwatch` and `--fullscreen`; the
shots above use both.

## Building

The UI toolkit is not on crates.io, so it comes from sibling checkouts of the
GPUI fork and the toolkit's application libraries:

```sh
git clone https://github.com/coffeecode3d/clockwork
git clone https://github.com/denialwm/gpui
git clone https://github.com/denialwm/denial-apps
cd clockwork
cargo run --release
```

Rust 1.100 or newer, a Wayland session, and the usual Linux audio stack
(PipeWire or PulseAudio for the alarm sound; `hapticctl` for vibration, if the
device has a haptics service).

Tests need no window:

```sh
cargo test
```

### Installing on a phone

```sh
install -Dm755 target/release/clockwork /usr/lib/clockwork/clockwork
install -Dm644 packaging/io.github.coffeecode3d.Clockwork.desktop \
    /usr/share/applications/io.github.coffeecode3d.Clockwork.desktop
install -Dm644 packaging/io.github.coffeecode3d.Clockwork.svg \
    /usr/share/icons/hicolor/scalable/apps/io.github.coffeecode3d.Clockwork.svg
install -Dm644 packaging/clockwork-alarmd.service /usr/lib/systemd/user/clockwork-alarmd.service
install -Dm644 packaging/io.github.coffeecode3d.Clockwork.service \
    /usr/share/dbus-1/services/io.github.coffeecode3d.Clockwork.service
systemctl --user daemon-reload
systemctl --user enable --now clockwork-alarmd.service
```

The launcher picks the desktop entry up from `/usr/share/applications`.

## Releases

Each release ships an aarch64 Linux build (the phone this was made on) as
`clockwork-VERSION-aarch64-linux.tar.gz`, with the desktop entry, icon and
units.

## License

GPL-3.0-or-later: the app is ours, and it links the toolkit's GPL libraries.
See [LICENSE](LICENSE).
