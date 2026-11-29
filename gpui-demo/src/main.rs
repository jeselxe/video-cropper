mod app;
mod audio;
mod bg;
mod child;
mod concat;
mod cover;
mod crop;
mod export;
mod keys;
mod media;
mod model;
mod preview;
mod proxy;
mod utils;
mod widgets;

use gpui::{px, size, App, AppContext, Bounds, WindowBounds, WindowOptions};

use utils::{clean_stale_temp_files, load_cover_backgrounds, load_cover_teams};

fn main() {
    // Sweep leftovers from previous runs without delaying first paint.
    std::thread::spawn(|| clean_stale_temp_files(std::time::Duration::from_secs(24 * 60 * 60)));

    gpui::Application::new().run(|cx: &mut App| {
        let cover_teams = load_cover_teams();
        let cover_backgrounds = load_cover_backgrounds();
        let today = chrono::Local::now().format("%d/%m/%Y").to_string();
        // The crop/concat layouts need 640 px of preview + a 12 px gap + a
        // 300 px inspector + 12 px page padding; 1200 leaves the preview
        // column some slack instead of squeezing the inspector.
        let bounds = Bounds::centered(None, size(px(1200.), px(980.0)), cx);
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(1000.), px(720.))),
                    ..Default::default()
                },
                move |_, cx| {
                    cx.new(move |_| app::CropPreview::new(cover_teams, cover_backgrounds, today))
                },
            )
            .unwrap();

        let view = window.update(cx, |_, _, cx| cx.entity()).unwrap();
        cx.observe_keystrokes(move |event, _window, cx| {
            let _ = view.update(cx, |this, cx| {
                // A focused score/matchday field owns the keyboard until it is
                // dismissed, so digits never reach the global shortcuts.
                if this.cover_edit_field.is_some() {
                    if this.apply_score_keystroke(&event.keystroke) {
                        cx.notify();
                    }
                    return;
                }
                let Some(command) = keys::resolve(&event.keystroke) else {
                    return;
                };
                if this.handle_command(command, cx) {
                    cx.notify();
                }
            });
        })
        .detach();

        cx.activate(true);
    });
}
