use std::path::Path;

use gpui::{div, img, prelude::*, px, rgb, AnyElement, Context, MouseButton};

use crate::app::CropPreview;
use crate::bg;
use crate::model::*;
use crate::widgets;
use crate::youtube::{self, AuthState};

/// Which upload field owns the keyboard.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum UploadField {
    Title,
    Description,
}

/// Text state for the upload screen.
///
/// Plain data with plain methods: the editing rules are testable without a
/// window, and tickets 02-06 can hang the transfer state next to it.
#[derive(Clone, Default)]
pub(crate) struct UploadForm {
    pub(crate) title: String,
    pub(crate) description: String,
    pub(crate) focus: Option<UploadField>,
}

/// Human-readable file size: `48.3 MB` below a gigabyte, `1.42 GB` above.
pub(crate) fn format_size(bytes: u64) -> String {
    const MB: f64 = 1_000_000.0;
    const GB: f64 = 1_000_000_000.0;
    let bytes = bytes as f64;
    if bytes >= GB {
        format!("{:.2} GB", bytes / GB)
    } else {
        format!("{:.1} MB", bytes / MB)
    }
}

/// Size of a finished concat, or `None` when the file vanished between the
/// export and opening the screen.
pub(crate) fn file_size(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|meta| meta.len())
}

/// YouTube title pre-filled from the match details the Cover tab already holds.
pub(crate) fn suggest_title(
    home: &str,
    away: &str,
    home_score: u32,
    away_score: u32,
    matchday: u32,
    competition: char,
) -> String {
    format!(
        "{home} {home_score}-{away_score} {away} · J{matchday} · {}",
        competition_label(competition)
    )
}

/// Editable description skeleton built from the same match details.
pub(crate) fn suggest_description(
    home: &str,
    away: &str,
    home_score: u32,
    away_score: u32,
    matchday: u32,
    date: &str,
    competition: char,
) -> String {
    format!(
        "{home} {home_score}-{away_score} {away}\nJornada {matchday} · {} · {date}",
        competition_label(competition)
    )
}

/// `m` / `f` on the Cover tab mean the men's / women's competition.
pub(crate) fn competition_label(competition: char) -> &'static str {
    if competition == 'f' {
        "Femenina"
    } else {
        "Masculina"
    }
}

impl UploadForm {
    /// Pre-fill from the cover details, but never overwrite what the editor
    /// already typed (reopening the screen keeps their edits).
    pub(crate) fn prefill(&mut self, title: String, description: String) {
        if self.title.is_empty() {
            self.title = title;
        }
        if self.description.is_empty() {
            self.description = description;
        }
    }

    /// Apply one keystroke to the focused field. Returns whether anything
    /// changed. `escape` is handled by the caller, which owns the overlay.
    pub(crate) fn type_keystroke(&mut self, key: &str, text: Option<&str>) -> bool {
        let Some(field) = self.focus else {
            return false;
        };
        match key {
            "backspace" | "delete" => match self.buffer_mut(field).pop() {
                Some(_) => true,
                None => false,
            },
            "enter" | "return" | "tab" => match field {
                // A title is one line: Enter moves on to the description.
                UploadField::Title => {
                    self.focus = Some(UploadField::Description);
                    true
                }
                UploadField::Description => {
                    self.buffer_mut(field).push('\n');
                    true
                }
            },
            _ => {
                let Some(text) = text else {
                    return false;
                };
                let mut changed = false;
                for ch in text.chars() {
                    // Control characters (arrows, function keys) are not text.
                    if ch.is_control() || (field == UploadField::Title && ch == '\n') {
                        continue;
                    }
                    self.buffer_mut(field).push(ch);
                    changed = true;
                }
                changed
            }
        }
    }

    fn buffer_mut(&mut self, field: UploadField) -> &mut String {
        match field {
            UploadField::Title => &mut self.title,
            UploadField::Description => &mut self.description,
        }
    }
}

impl CropPreview {
    /// Open the upload screen for the finished concat, pre-filled from the
    /// match details the Cover tab already holds, and ask YouTube who we are
    /// connected as. Nothing here touches the network on the UI thread.
    pub(crate) fn open_upload(&mut self, cx: &mut Context<Self>) {
        if self.concat_output.is_none() {
            return;
        }
        let home = self
            .cover_teams
            .get(self.cover_home)
            .map(|t| t.name.clone())
            .unwrap_or_else(|| "Home".into());
        let away = self
            .cover_teams
            .get(self.cover_away)
            .map(|t| t.name.clone())
            .unwrap_or_else(|| "Away".into());
        self.upload_form.prefill(
            suggest_title(
                &home,
                &away,
                self.cover_home_score,
                self.cover_away_score,
                self.cover_matchday,
                self.cover_competition,
            ),
            suggest_description(
                &home,
                &away,
                self.cover_home_score,
                self.cover_away_score,
                self.cover_matchday,
                &self.cover_date,
                self.cover_competition,
            ),
        );
        self.upload_form.focus = None;
        self.show_upload = true;
        self.refresh_youtube_status(cx);
    }

    /// One worker round-trip that answers "are we connected, and to which
    /// channel?" from the Keychain plus `channels.list`. With no stored token
    /// it never sends a request, so opening the screen stays offline-safe.
    pub(crate) fn refresh_youtube_status(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.youtube_auth,
            Some(AuthState::Connecting) | Some(AuthState::Connected { .. })
        ) {
            return;
        }
        let auth = self.youtube.clone();
        bg::run(
            cx,
            move || {
                let mut session = youtube::lock(&auth);
                if !session.has_stored_token()? {
                    return Ok(None);
                }
                session.channel_name().map(Some)
            },
            |this, result, _cx| {
                this.youtube_auth = Some(match result {
                    Ok(Some(channel)) => AuthState::Connected { channel },
                    Ok(None) => AuthState::Disconnected,
                    Err(error) => AuthState::Failed {
                        message: error.message(),
                    },
                });
            },
        );
    }

    /// Run the whole OAuth flow on a worker thread: it blocks on the browser,
    /// so the window keeps painting while the editor signs in.
    pub(crate) fn youtube_sign_in(&mut self, cx: &mut Context<Self>) {
        if matches!(self.youtube_auth, Some(AuthState::Connecting)) {
            return;
        }
        self.youtube_auth = Some(AuthState::Connecting);
        let auth = self.youtube.clone();
        bg::run(
            cx,
            move || {
                let mut session = youtube::lock(&auth);
                youtube::sign_in(&mut session, &youtube::open_url)
            },
            |this, result, _cx| {
                this.youtube_auth = Some(match result {
                    Ok(channel) => AuthState::Connected { channel },
                    Err(error) => AuthState::Failed {
                        message: error.message(),
                    },
                });
            },
        );
        cx.notify();
    }

    /// Forget the token. The Keychain write happens off the UI thread; the
    /// screen shows the signed-out rows immediately.
    pub(crate) fn youtube_disconnect(&mut self, cx: &mut Context<Self>) {
        let auth = self.youtube.clone();
        self.youtube_auth = Some(AuthState::Disconnected);
        bg::run(
            cx,
            move || youtube::lock(&auth).sign_out(),
            |this, result, _cx| {
                if let Err(error) = result {
                    this.youtube_auth = Some(AuthState::Failed {
                        message: error.message(),
                    });
                }
            },
        );
        cx.notify();
    }

    pub(crate) fn close_upload(&mut self) {
        self.show_upload = false;
        self.upload_form.focus = None;
    }

    /// Keystrokes while the upload screen is up. `Esc` closes it; otherwise the
    /// focused field owns the keyboard so global shortcuts never fire mid-word.
    /// Returns whether anything changed.
    pub(crate) fn handle_upload_keystroke(&mut self, keystroke: &gpui::Keystroke) -> bool {
        if keystroke.key == "escape" {
            let was_open = self.show_upload;
            self.close_upload();
            return was_open;
        }
        self.upload_form
            .type_keystroke(&keystroke.key, keystroke.key_char.as_deref())
    }

    pub(crate) fn render_upload(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let focus = self.upload_form.focus;
        let title = self.upload_form.title.clone();
        let description = self.upload_form.description.clone();
        let auth_state = self.youtube_auth.clone();

        let mut card = div()
            .id("upload-card")
            .w(px(640.0))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .rounded_md()
            .shadow_lg()
            .text_color(rgb(TEXT))
            .on_click(cx.listener(|_this, _event, _window, cx| {
                cx.stop_propagation();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(TEXT))
                            .child("Upload to YouTube"),
                    )
                    .child(div().text_xs().text_color(rgb(MUTED)).child("Esc to close")),
            );

        card = card.child(
            widgets::panel()
                .flex()
                .gap_2()
                .items_center()
                .child(thumbnail(self.cover_path.as_ref()))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(widgets::section_label("Concat output"))
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(TEXT))
                                .child(output_name(self.concat_output.as_ref())),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(output_size(self.concat_output.as_ref())),
                        ),
                ),
        );

        card = card.child(auth_panel(auth_state.as_ref(), cx));

        card = card
            .child(text_field(
                cx,
                UploadField::Title,
                "Title",
                &title,
                "Match title",
                px(32.0),
                focus == Some(UploadField::Title),
            ))
            .child(text_field(
                cx,
                UploadField::Description,
                "Description",
                &description,
                "Describe the match",
                px(96.0),
                focus == Some(UploadField::Description),
            ))
            .child(
                widgets::panel()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(widgets::stat_row("Playlist", "—".into()))
                    .child(widgets::stat_row("Visibility", "Oculto (unlisted)".into()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("Playlists load once the upload steps land."),
                    ),
            );

        card = card
            .child(
                div()
                    .id("upload-start")
                    .h(px(36.0))
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(PANEL_ALT))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .rounded_sm()
                    .text_color(rgb(0x5a616b))
                    .child("Start upload"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("Start upload stays disabled until the transfer lands."),
            );

        div()
            .id("upload-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::rgba(0x000000aa))
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.close_upload();
                cx.notify();
            }))
            .child(card)
            .into_any_element()
    }
}

/// Plain-language errors read in red, everything else in the muted grey.
const ERROR_TEXT: u32 = 0xf87171;

/// The YouTube connection row: sign in, waiting, connected, or the reason the
/// last attempt failed. Sits inside the upload card, above the metadata fields.
fn auth_panel(state: Option<&AuthState>, cx: &mut Context<CropPreview>) -> AnyElement {
    let mut panel = widgets::panel()
        .flex()
        .flex_col()
        .gap_1()
        .child(widgets::section_label("YouTube"));

    match state {
        None | Some(AuthState::Disconnected) => {
            panel = panel
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child("Sign in with the Google account that owns the channel."),
                )
                .child(widgets::button_cx(
                    cx,
                    "Sign in to YouTube",
                    "youtube-sign-in",
                    |this, _event, cx| this.youtube_sign_in(cx),
                ));
        }
        Some(AuthState::Connecting) => {
            panel = panel.child(div().text_xs().text_color(rgb(MUTED)).child(
                "Waiting for the browser — finish the Google sign-in there and this row updates.",
            ));
        }
        Some(AuthState::Connected { channel }) => {
            panel = panel
                .child(widgets::stat_row("Channel", channel.clone()))
                .child(widgets::button_cx(
                    cx,
                    "Disconnect",
                    "youtube-disconnect",
                    |this, _event, cx| this.youtube_disconnect(cx),
                ));
        }
        Some(AuthState::Failed { message }) => {
            panel = panel
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(ERROR_TEXT))
                        .child(message.clone()),
                )
                .child(widgets::button_cx(
                    cx,
                    "Try signing in again",
                    "youtube-sign-in",
                    |this, _event, cx| this.youtube_sign_in(cx),
                ));
        }
    }

    panel.into_any_element()
}

/// Cover JPEG currently on disk, shown as the upload thumbnail.
fn thumbnail(cover: Option<&std::path::PathBuf>) -> AnyElement {
    let frame = div()
        .w(px(160.0))
        .h(px(90.0))
        .bg(rgb(0x070809))
        .border_1()
        .border_color(rgb(BORDER))
        .rounded_sm()
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .text_color(rgb(MUTED));
    match cover {
        Some(path) => frame.child(img(path.clone()).w(px(160.0)).h(px(90.0))),
        None => frame.child("No cover yet — generate one in the Cover tab."),
    }
    .into_any_element()
}

fn output_name(output: Option<&std::path::PathBuf>) -> String {
    output
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .map(|name| name.to_string())
        .unwrap_or_else(|| "No finished export".into())
}

fn output_size(output: Option<&std::path::PathBuf>) -> String {
    output
        .and_then(|path| file_size(path))
        .map(format_size)
        .unwrap_or_else(|| "—".into())
}

/// A clickable text box. Multi-line text is rendered line by line with a block
/// caret on the last line, so the editor can see where typing lands.
fn text_field(
    cx: &mut Context<CropPreview>,
    which: UploadField,
    label: &'static str,
    text: &str,
    placeholder: &'static str,
    height: gpui::Pixels,
    focused: bool,
) -> AnyElement {
    let mut lines = text
        .split('\n')
        .map(|line| line.to_string())
        .collect::<Vec<_>>();
    if let Some(last) = lines.last_mut() {
        if focused {
            last.push('▌');
        }
    }
    let empty = text.is_empty();
    let mut boxed = div()
        .h(height)
        .w_full()
        .px_2()
        .py_1()
        .bg(rgb(BG))
        .border_1()
        .border_color(rgb(if focused { ACCENT } else { BORDER }))
        .rounded_sm()
        .overflow_hidden()
        .flex()
        .flex_col()
        .cursor_text();
    if empty && !focused {
        boxed = boxed.text_color(rgb(MUTED)).child(placeholder);
    } else {
        for line in lines {
            boxed = boxed.child(div().text_sm().text_color(rgb(TEXT)).child(line));
        }
    }
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(widgets::section_label(label))
        .child(boxed.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event, _window, cx| {
                this.upload_form.focus = Some(which);
                cx.notify();
            }),
        ))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_in_megabytes_below_a_gigabyte() {
        assert_eq!(format_size(0), "0.0 MB");
        assert_eq!(format_size(48_300_000), "48.3 MB");
        assert_eq!(format_size(999_000_000), "999.0 MB");
    }

    #[test]
    fn sizes_read_in_gigabytes_from_one_gigabyte() {
        assert_eq!(format_size(1_000_000_000), "1.00 GB");
        assert_eq!(format_size(2_412_500_000), "2.41 GB");
    }

    #[test]
    fn title_follows_the_match_line() {
        assert_eq!(
            suggest_title("Palencia", "León", 2, 1, 5, 'm'),
            "Palencia 2-1 León · J5 · Masculina"
        );
        assert_eq!(
            suggest_title("A", "B", 0, 0, 1, 'f'),
            "A 0-0 B · J1 · Femenina"
        );
    }

    #[test]
    fn description_is_a_multiline_match_skeleton() {
        assert_eq!(
            suggest_description("Palencia", "León", 2, 1, 5, "12/04/2026", 'f'),
            "Palencia 2-1 León\nJornada 5 · Femenina · 12/04/2026"
        );
    }

    #[test]
    fn prefill_fills_empty_fields_only() {
        let mut form = UploadForm::default();
        form.prefill("Title".into(), "Desc".into());
        assert_eq!(form.title, "Title");
        assert_eq!(form.description, "Desc");

        form.title = "Edited".into();
        form.prefill("Suggested".into(), "Other".into());
        assert_eq!(form.title, "Edited");
        assert_eq!(form.description, "Desc");
    }

    #[test]
    fn typing_appends_to_the_focused_field() {
        let mut form = UploadForm {
            focus: Some(UploadField::Title),
            ..Default::default()
        };
        assert!(form.type_keystroke("a", Some("a")));
        assert!(form.type_keystroke("b", Some("b")));
        assert_eq!(form.title, "ab");
        assert_eq!(form.description, "");
    }

    #[test]
    fn unfocused_form_ignores_text() {
        let mut form = UploadForm::default();
        assert!(!form.type_keystroke("a", Some("a")));
        assert_eq!(form.title, "");
    }

    #[test]
    fn backspace_removes_the_last_character() {
        let mut form = UploadForm {
            title: "León".into(),
            focus: Some(UploadField::Title),
            ..Default::default()
        };
        assert!(form.type_keystroke("backspace", None));
        assert_eq!(form.title, "Leó");
        // `pop` is char-wise, so a two-byte `ó` goes in one press.
        for expected in ["Le", "L", ""] {
            assert!(form.type_keystroke("backspace", None));
            assert_eq!(form.title, expected);
        }
        assert!(!form.type_keystroke("backspace", None));
    }

    #[test]
    fn enter_moves_from_title_to_description_then_inserts_newlines() {
        let mut form = UploadForm {
            title: "Title".into(),
            focus: Some(UploadField::Title),
            ..Default::default()
        };
        assert!(form.type_keystroke("enter", None));
        assert_eq!(form.focus, Some(UploadField::Description));

        form.type_keystroke("a", Some("a"));
        form.type_keystroke("enter", None);
        form.type_keystroke("b", Some("b"));
        assert_eq!(form.description, "a\nb");
        assert_eq!(form.title, "Title");
    }

    #[test]
    fn control_characters_are_not_text() {
        let mut form = UploadForm {
            focus: Some(UploadField::Description),
            ..Default::default()
        };
        assert!(!form.type_keystroke("left", Some("\u{1b}")));
        assert_eq!(form.description, "");
        assert!(form.type_keystroke("é", Some("é")));
        assert_eq!(form.description, "é");
    }
}
