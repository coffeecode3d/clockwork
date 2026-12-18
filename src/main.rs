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
    application()
        .with_assets(denial_look_gpui::Assets)
        .run(|cx: &mut App| {
            denial_look_gpui::zoom_app(denial_look::Surface::Window);
            cx.bind_keys([
                KeyBinding::new("back", Back, None),
                KeyBinding::new("escape", Back, None),
            ]);
            denial_look_gpui::input::bind_keys(cx);
            let bounds = Bounds::centered(None, size(px(540.), px(1100.)), cx);
            let opened = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_background: WindowBackgroundAppearance::Transparent,
                    titlebar: Some(TitlebarOptions {
                        title: Some("Clock".into()),
                        ..Default::default()
                    }),
                    app_id: Some("io.github.coffeecode3d.Clockwork".into()),
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| Clock::new(window, cx)),
            );
            opened.detach();
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            cx.activate(true);
        });
}
