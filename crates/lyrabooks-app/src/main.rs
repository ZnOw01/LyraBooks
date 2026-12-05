//! Native Rune desktop application entrypoint for LyraBooks.

mod icons;
mod scenes;
mod state;
mod theme;
mod views;

#[cfg(test)]
mod tests;

use rune::{App, AppSpec, Key, KeyEvent, Tx};
use state::AppState;

/// Constructs the LyraBooks [`AppSpec`].
pub fn app_spec() -> AppSpec<AppState> {
    let mut spec = AppSpec::new("LyraBooks", (1120.0, 760.0), AppState::init, views::view);
    spec.min_size = Some((760.0, 560.0));
    spec.scenes = scenes::SCENES;
    spec.setup = Some(AppState::setup_waker);
    spec.poll = Some(AppState::poll);
    spec.on_key = Some(handle_global_key);
    spec
}

fn handle_global_key(s: &mut AppState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.is_command('k') {
        tx.focus("search-input", true);
        return true;
    }
    if ev.is_command('/') || (matches!(&ev.key, Key::Text(t) if t == "?") && !tx.text_focused()) {
        if s.shortcuts_open {
            s.close_shortcuts();
        } else {
            s.open_shortcuts();
        }
        return true;
    }
    if ev.key == Key::Escape {
        if s.shortcuts_open {
            s.close_shortcuts();
            return true;
        }
        if s.settings_open {
            s.close_settings();
            return true;
        }
    }
    false
}

fn main() {
    if !rune::is_headless() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
            )
            .try_init();
    }

    rune::set_app_id("dev.lyrabooks.app");

    let app = App::new(app_spec());
    let handle = app.handle();

    app.on_ready(move |_| {
        if !rune::is_headless() {
            handle.update(|s, _| s.spawn_initial_auth_check());
        }
    })
    .on_close(|s, _| s.shutdown())
    .on_quit(|s, _| s.shutdown())
    .run();
}
