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
mod upload;
mod utils;
mod widgets;
mod youtube;

use gpui::{px, size, App, AppContext, Bounds, WindowBounds, WindowOptions};

use utils::{
    clean_stale_temp_files, extend_path_for_gui_launch, load_cover_backgrounds, load_cover_teams,
};

fn main() {
    extend_path_for_gui_launch();

    // Sweep leftovers from previous runs without delaying first paint.
    std::thread::spawn(|| clean_stale_temp_files(std::time::Duration::from_secs(24 * 60 * 60)));

    gpui::Application::new().run(|cx: &mut App| {
        let cover_teams = load_cover_teams();
        let cover_backgrounds = load_cover_backgrounds();
        let today = chrono::Local::now().format("%d/%m/%Y").to_string();
        // The crop/concat layouts need 640 px of preview + a 12 px gap + a
        // 300 px inspector + page padding; 1200 leaves the preview column
        // some slack. Clamp the height to the display so the status footer is
        // never pushed below the visible screen.
        let available = cx
            .primary_display()
            .map(|display| display.bounds().size)
            .unwrap_or(size(px(1200.), px(980.)));
        let display_width: f32 = available.width.into();
        let display_height: f32 = available.height.into();
        let width = (display_width - 80.0).clamp(1000.0, 1200.0);
        let height = (display_height - 100.0).clamp(720.0, 900.0);
        let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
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
                // The upload screen owns the keyboard while it is open: text
                // fields must not trigger global shortcuts, and Esc closes it.
                if this.show_upload {
                    if this.handle_upload_keystroke(&event.keystroke) {
                        cx.notify();
                    }
                    return;
                }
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
