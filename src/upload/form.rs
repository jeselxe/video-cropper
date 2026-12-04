use std::path::Path;

use crate::youtube;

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
    /// What the finalize call will set. **Oculto (unlisted)** unless the editor
    /// picks `private`; `public` is not representable (`youtube::Visibility`).
    pub(crate) visibility: youtube::Visibility,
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
