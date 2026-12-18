//! Serein's neighbour: a clock for Denial phones, drawn with the shell's own
//! materials.

mod clock;
mod daemon;
mod model;
mod notify;
mod sound;

use gpui::{
    App, Bounds, KeyBinding, TitlebarOptions, WindowBackgroundAppearance, WindowBounds,
    WindowOptions, actions, prelude::*, px, size,
};
use gpui_platform::application;

use crate::clock::Clock;

actions!(clock, [Back]);

fn main() {
    // A previous run killed mid-alarm may have left the outputs raised.
    sound::recover();
    // The same binary is the background half: systemd starts it with --daemon
    // and phonewave-pushd can D-Bus activate it by name.
    if std::env::args().skip(1).any(|arg| arg == "--daemon") {
        daemon::run();
        return;
    }
    // A tab to open on, and a window covering the output, for screenshots.
    let mut tab = model::Tab::default();
    let mut fullscreen = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--tab" => {
                if let Some(name) = args.next() {
                    tab = model::Tab::from_name(&name).unwrap_or_default();
                }
            }
            "--fullscreen" => fullscreen = true,
            _ => {}
        }
    }
    application()
        .with_assets(denial_look_gpui::Assets)
        .run(move |cx: &mut App| {
            denial_look_gpui::zoom_app(denial_look::Surface::Window);
            cx.bind_keys([
                KeyBinding::new("back", Back, None),
                KeyBinding::new("escape", Back, None),
            ]);
            denial_look_gpui::input::bind_keys(cx);
            let bounds = Bounds::centered(None, size(px(540.), px(1100.)), cx);
            let window_bounds = if fullscreen {
                WindowBounds::Fullscreen(bounds)
            } else {
                WindowBounds::Windowed(bounds)
            };
            let opened = cx.open_window(
                WindowOptions {
                    window_bounds: Some(window_bounds),
                    window_background: WindowBackgroundAppearance::Transparent,
                    titlebar: Some(TitlebarOptions {
                        title: Some("Clock".into()),
                        ..Default::default()
                    }),
                    app_id: Some("io.github.coffeecode3d.Clockwork".into()),
                    ..Default::default()
                },
                move |window, cx| cx.new(|cx| Clock::new(window, cx, tab)),
            );
            opened.detach();
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            cx.activate(true);
        });
}
