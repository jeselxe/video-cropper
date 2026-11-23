mod app;
mod bg;
mod concat;
mod cover;
mod crop;
mod export;
mod media;
mod model;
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
                let Some(field) = this.cover_edit_field else {
                    return;
                };
                let mut changed = false;
                if event.keystroke.key == "escape" {
                    this.cover_edit_field = None;
                    changed = true;
                } else if event.keystroke.key == "backspace" {
                    match field {
                        0 => this.cover_home_score /= 10,
                        1 => this.cover_away_score /= 10,
                        _ => this.cover_matchday = (this.cover_matchday / 10).max(1),
                    }
                    changed = true;
                } else if let Some(text) = &event.keystroke.key_char {
                    for ch in text.chars() {
                        if let Some(d) = ch.to_digit(10) {
                            match field {
                                0 => {
                                    this.cover_home_score =
                                        this.cover_home_score.saturating_mul(10).saturating_add(d)
                                }
                                1 => {
                                    this.cover_away_score =
                                        this.cover_away_score.saturating_mul(10).saturating_add(d)
                                }
                                _ => {
                                    this.cover_matchday =
                                        this.cover_matchday.saturating_mul(10).saturating_add(d)
                                }
                            }
                            changed = true;
                        }
                    }
                }
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();

        cx.activate(true);
    });
}
