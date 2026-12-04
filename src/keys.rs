use gpui::{div, prelude::*, px, rgb, AnyElement, Context, Keystroke};

use crate::app::CropPreview;
use crate::model::*;

/// Everything the keyboard can ask the app to do. Commands are intents, not
/// widgets: the same key can mean "seek" in Crop and "reorder" in Concat, and
/// that mapping lives in [`CropPreview::handle_command`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Command {
    ToolCrop,
    ToolConcat,
    ToolCover,
    Dismiss,
    AddFiles,
    Export,
    TogglePlayback,
    Rewind,
    Pause,
    FastForward,
    PullFrame,
    SetIn,
    SetOut,
    SeekBack,
    SeekForward,
    SeekBackFine,
    SeekForwardFine,
    SeekStart,
    SeekEnd,
    SelectPrevious,
    SelectNext,
    Delete,
    NextBackground,
    PrevBackground,
    ToggleStrict,
    SwapTeams,
    GenerateCover,
    OpenUpload,
    ToggleHelp,
}

struct Bind {
    key: &'static str,
    /// `cmd` on macOS, `ctrl` elsewhere.
    primary: bool,
    shift: bool,
    command: Command,
}

/// Single source of truth for the app's shortcuts.
const BINDINGS: &[Bind] = &[
    Bind {
        key: "1",
        primary: true,
        shift: false,
        command: Command::ToolCrop,
    },
    Bind {
        key: "2",
        primary: true,
        shift: false,
        command: Command::ToolConcat,
    },
    Bind {
        key: "3",
        primary: true,
        shift: false,
        command: Command::ToolCover,
    },
    Bind {
        key: "escape",
        primary: false,
        shift: false,
        command: Command::Dismiss,
    },
    Bind {
        key: "o",
        primary: true,
        shift: false,
        command: Command::AddFiles,
    },
    Bind {
        key: "e",
        primary: true,
        shift: false,
        command: Command::Export,
    },
    Bind {
        key: "space",
        primary: false,
        shift: false,
        command: Command::TogglePlayback,
    },
    Bind {
        key: "j",
        primary: false,
        shift: false,
        command: Command::Rewind,
    },
    Bind {
        key: "k",
        primary: false,
        shift: false,
        command: Command::Pause,
    },
    Bind {
        key: "l",
        primary: false,
        shift: false,
        command: Command::FastForward,
    },
    Bind {
        key: "f",
        primary: false,
        shift: false,
        command: Command::PullFrame,
    },
    Bind {
        key: "i",
        primary: false,
        shift: false,
        command: Command::SetIn,
    },
    Bind {
        key: "o",
        primary: false,
        shift: false,
        command: Command::SetOut,
    },
    Bind {
        key: "left",
        primary: false,
        shift: false,
        command: Command::SeekBack,
    },
    Bind {
        key: "right",
        primary: false,
        shift: false,
        command: Command::SeekForward,
    },
    Bind {
        key: "left",
        primary: false,
        shift: true,
        command: Command::SeekBackFine,
    },
    Bind {
        key: "right",
        primary: false,
        shift: true,
        command: Command::SeekForwardFine,
    },
    Bind {
        key: "home",
        primary: false,
        shift: false,
        command: Command::SeekStart,
    },
    Bind {
        key: "end",
        primary: false,
        shift: false,
        command: Command::SeekEnd,
    },
    Bind {
        key: "up",
        primary: false,
        shift: false,
        command: Command::SelectPrevious,
    },
    Bind {
        key: "down",
        primary: false,
        shift: false,
        command: Command::SelectNext,
    },
    Bind {
        key: "backspace",
        primary: false,
        shift: false,
        command: Command::Delete,
    },
    Bind {
        key: "delete",
        primary: false,
        shift: false,
        command: Command::Delete,
    },
    Bind {
        key: "b",
        primary: false,
        shift: false,
        command: Command::NextBackground,
    },
    Bind {
        key: "b",
        primary: false,
        shift: true,
        command: Command::PrevBackground,
    },
    Bind {
        key: "s",
        primary: false,
        shift: false,
        command: Command::SwapTeams,
    },
    Bind {
        key: "t",
        primary: false,
        shift: false,
        command: Command::ToggleStrict,
    },
    Bind {
        key: "g",
        primary: false,
        shift: false,
        command: Command::GenerateCover,
    },
    Bind {
        key: "u",
        primary: true,
        shift: false,
        command: Command::OpenUpload,
    },
    Bind {
        key: "/",
        primary: false,
        shift: true,
        command: Command::ToggleHelp,
    },
];

/// Map a raw keystroke to a command. `alt` is kept free so that alt-combos
/// (character pickers, dead keys) never trigger a shortcut.
pub(crate) fn resolve(keystroke: &Keystroke) -> Option<Command> {
    let modifiers = &keystroke.modifiers;
    if modifiers.alt || modifiers.function {
        return None;
    }
    let primary = modifiers.secondary();
    BINDINGS
        .iter()
        .find(|bind| {
            bind.key.eq_ignore_ascii_case(&keystroke.key)
                && bind.primary == primary
                && bind.shift == modifiers.shift
        })
        .map(|bind| bind.command)
}

/// One-line hint for the status bar, so the shortcuts are discoverable without
/// a help screen.
pub(crate) fn hint(tool: Tool) -> &'static str {
    match tool {
        Tool::Crop => {
            "Space preview · F frame · I / O set in·out · ←/→ seek · ⌘E export · ? shortcuts"
        }
        Tool::Concat => {
            "⌘O add clips · ←/→ reorder · ↑/↓ select · ⌫ remove · ⌘E export · ⌘U upload · ? shortcuts"
        }
        Tool::Cover => "B background · S swap sides · T strict · G generate cover · ? shortcuts",
    }
}

/// A row in the cheat sheet. Key labels are derived from [`BINDINGS`], so the
/// sheet can never drift from what actually fires.
pub(crate) struct SheetEntry {
    command: Command,
    label: &'static str,
}

pub(crate) struct SheetSection {
    pub(crate) title: &'static str,
    pub(crate) entries: &'static [SheetEntry],
}

const GLOBAL_SHEET: &[SheetEntry] = &[
    SheetEntry {
        command: Command::ToolCrop,
        label: "Switch to Crop & Trim",
    },
    SheetEntry {
        command: Command::ToolConcat,
        label: "Switch to Concat",
    },
    SheetEntry {
        command: Command::ToolCover,
        label: "Switch to Cover",
    },
    SheetEntry {
        command: Command::AddFiles,
        label: "Open video (Crop) / add clips (Concat)",
    },
    SheetEntry {
        command: Command::Export,
        label: "Export clip / sequence / cover",
    },
    SheetEntry {
        command: Command::ToggleHelp,
        label: "Show or hide this sheet",
    },
    SheetEntry {
        command: Command::Dismiss,
        label: "Close menu, date picker or field",
    },
];

const CROP_SHEET: &[SheetEntry] = &[
    SheetEntry {
        command: Command::TogglePlayback,
        label: "Play or pause in-app",
    },
    SheetEntry {
        command: Command::Rewind,
        label: "Rewind 1 s",
    },
    SheetEntry {
        command: Command::Pause,
        label: "Pause playback",
    },
    SheetEntry {
        command: Command::FastForward,
        label: "Fast-forward 1 s",
    },
    SheetEntry {
        command: Command::PullFrame,
        label: "Pull frame at playhead",
    },
    SheetEntry {
        command: Command::SetIn,
        label: "Set In to playhead",
    },
    SheetEntry {
        command: Command::SetOut,
        label: "Set Out to playhead",
    },
    SheetEntry {
        command: Command::SeekBack,
        label: "Seek back 1 s",
    },
    SheetEntry {
        command: Command::SeekForward,
        label: "Seek forward 1 s",
    },
    SheetEntry {
        command: Command::SeekBackFine,
        label: "Seek back 0.1 s",
    },
    SheetEntry {
        command: Command::SeekForwardFine,
        label: "Seek forward 0.1 s",
    },
    SheetEntry {
        command: Command::SeekStart,
        label: "Jump to range start",
    },
    SheetEntry {
        command: Command::SeekEnd,
        label: "Jump to range end",
    },
];

const CONCAT_SHEET: &[SheetEntry] = &[
    SheetEntry {
        command: Command::AddFiles,
        label: "Add clips to the sequence",
    },
    SheetEntry {
        command: Command::SeekBack,
        label: "Move selected clip earlier",
    },
    SheetEntry {
        command: Command::SeekForward,
        label: "Move selected clip later",
    },
    SheetEntry {
        command: Command::SelectPrevious,
        label: "Select previous clip",
    },
    SheetEntry {
        command: Command::SelectNext,
        label: "Select next clip",
    },
    SheetEntry {
        command: Command::Delete,
        label: "Remove selected clip",
    },
    SheetEntry {
        command: Command::Export,
        label: "Export the sequence",
    },
    SheetEntry {
        command: Command::OpenUpload,
        label: "Upload the exported sequence to YouTube",
    },
];

const COVER_SHEET: &[SheetEntry] = &[
    SheetEntry {
        command: Command::NextBackground,
        label: "Next background",
    },
    SheetEntry {
        command: Command::PrevBackground,
        label: "Previous background",
    },
    SheetEntry {
        command: Command::SwapTeams,
        label: "Swap home and away (with scores)",
    },
    SheetEntry {
        command: Command::ToggleStrict,
        label: "Toggle strict mode",
    },
    SheetEntry {
        command: Command::GenerateCover,
        label: "Generate cover",
    },
];

/// Global section plus the section for the active tool.
pub(crate) fn sheet(tool: Tool) -> [SheetSection; 2] {
    let tool_section = match tool {
        Tool::Crop => SheetSection {
            title: "Crop & Trim",
            entries: CROP_SHEET,
        },
        Tool::Concat => SheetSection {
            title: "Concat",
            entries: CONCAT_SHEET,
        },
        Tool::Cover => SheetSection {
            title: "Cover",
            entries: COVER_SHEET,
        },
    };
    [
        SheetSection {
            title: "Global",
            entries: GLOBAL_SHEET,
        },
        tool_section,
    ]
}

impl SheetEntry {
    pub(crate) fn label(&self) -> &'static str {
        self.label
    }

    /// Every keystroke bound to this command, e.g. `"⌫ / ⌦"`.
    pub(crate) fn keys(&self) -> String {
        BINDINGS
            .iter()
            .filter(|bind| bind.command == self.command)
            .map(display_bind)
            .collect::<Vec<_>>()
            .join(" / ")
    }
}

fn display_bind(bind: &Bind) -> String {
    let mut text = String::new();
    if bind.primary {
        text.push('⌘');
    }
    if bind.shift {
        text.push('⇧');
    }
    text.push_str(&display_key(bind.key));
    text
}

fn display_key(key: &str) -> String {
    match key {
        "left" => "←".into(),
        "right" => "→".into(),
        "up" => "↑".into(),
        "down" => "↓".into(),
        "space" => "Space".into(),
        "escape" => "Esc".into(),
        "backspace" => "⌫".into(),
        "delete" => "⌦".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        "/" => "?".into(),
        other => other.to_uppercase(),
    }
}

impl CropPreview {
    /// Run a keyboard command against the active tool.
    ///
    /// Returns whether anything changed, so the caller can decide to repaint.
    pub(crate) fn handle_command(&mut self, command: Command, cx: &mut Context<Self>) -> bool {
        match command {
            Command::ToolCrop | Command::ToolConcat | Command::ToolCover => {
                let tool = match command {
                    Command::ToolCrop => Tool::Crop,
                    Command::ToolConcat => Tool::Concat,
                    _ => Tool::Cover,
                };
                if self.active_tool == tool {
                    false
                } else {
                    self.active_tool = tool;
                    true
                }
            }

            Command::Dismiss => {
                let had_overlay = self.cover_team_menu.is_some()
                    || self.cover_date_picker
                    || self.cover_edit_field.is_some()
                    || self.show_upload
                    || self.show_shortcuts;
                self.cover_team_menu = None;
                self.cover_date_picker = false;
                self.cover_edit_field = None;
                self.show_shortcuts = false;
                if self.show_upload {
                    self.close_upload();
                }
                had_overlay
            }

            Command::AddFiles => match self.active_tool {
                Tool::Crop => {
                    self.pick_video(cx);
                    true
                }
                Tool::Concat => {
                    self.add_concat_files(cx);
                    true
                }
                Tool::Cover => false,
            },

            Command::Export => match self.active_tool {
                Tool::Crop => {
                    if self.video_path.is_none() {
                        return false;
                    }
                    self.pick_export_path(cx);
                    true
                }
                Tool::Concat => {
                    if self.concat_files.len() < 2 {
                        return false;
                    }
                    self.pick_concat_export_path(cx);
                    true
                }
                Tool::Cover => {
                    self.cover_generate(cx);
                    true
                }
            },

            Command::TogglePlayback => {
                if self.active_tool != Tool::Crop || self.video_path.is_none() {
                    return false;
                }
                self.toggle_playback(cx);
                true
            }

            Command::Rewind | Command::FastForward => {
                if self.active_tool != Tool::Crop || self.video_path.is_none() {
                    return false;
                }
                let direction = if command == Command::Rewind {
                    -1.0
                } else {
                    1.0
                };
                self.seek_by(direction, cx);
                true
            }

            Command::Pause => {
                if self.active_tool != Tool::Crop
                    || self.video_path.is_none()
                    || !self.engine.is_playing()
                {
                    return false;
                }
                self.pause_playback(cx);
                true
            }

            Command::PullFrame => {
                if self.video_path.is_some() {
                    self.refresh_frame(cx);
                    true
                } else {
                    false
                }
            }

            Command::SetIn => {
                if self.video_path.is_none() {
                    return false;
                }
                self.start = self.current_time.min(self.end - 0.25).max(0.0);
                self.sync_range();
                true
            }

            Command::SetOut => {
                if self.video_path.is_none() {
                    return false;
                }
                self.end = self.current_time.max(self.start + 0.25).min(self.duration);
                self.sync_range();
                true
            }

            Command::SeekBack | Command::SeekForward => {
                let dir = if command == Command::SeekBack {
                    -1.0
                } else {
                    1.0
                };
                match self.active_tool {
                    Tool::Crop => {
                        self.seek_by(dir, cx);
                        true
                    }
                    Tool::Concat => {
                        self.move_concat(dir as isize);
                        true
                    }
                    Tool::Cover => {
                        self.cover_move_bg(dir as isize);
                        true
                    }
                }
            }

            Command::SeekBackFine | Command::SeekForwardFine => {
                if self.active_tool != Tool::Crop {
                    return false;
                }
                let dir = if command == Command::SeekBackFine {
                    -0.1
                } else {
                    0.1
                };
                self.seek_by(dir, cx);
                true
            }

            Command::SeekStart | Command::SeekEnd => {
                if self.active_tool != Tool::Crop {
                    return false;
                }
                let time = if command == Command::SeekStart {
                    self.start
                } else {
                    self.end
                };
                self.seek_to(time, cx);
                true
            }

            Command::SelectPrevious | Command::SelectNext => {
                if self.active_tool != Tool::Concat || self.concat_files.is_empty() {
                    return false;
                }
                let last = self.concat_files.len() - 1;
                self.concat_selected = if command == Command::SelectPrevious {
                    self.concat_selected.saturating_sub(1)
                } else {
                    (self.concat_selected + 1).min(last)
                };
                true
            }

            Command::Delete => match self.active_tool {
                Tool::Concat => {
                    if self.concat_files.is_empty() {
                        false
                    } else {
                        self.remove_concat();
                        true
                    }
                }
                _ => false,
            },

            Command::NextBackground | Command::PrevBackground => {
                if self.active_tool != Tool::Cover {
                    return false;
                }
                let dir = if command == Command::NextBackground {
                    1
                } else {
                    -1
                };
                self.cover_move_bg(dir);
                true
            }

            Command::ToggleStrict => {
                if self.active_tool != Tool::Cover {
                    return false;
                }
                self.cover_strict = !self.cover_strict;
                true
            }

            Command::SwapTeams => {
                if self.active_tool != Tool::Cover {
                    return false;
                }
                std::mem::swap(&mut self.cover_home, &mut self.cover_away);
                std::mem::swap(&mut self.cover_home_score, &mut self.cover_away_score);
                true
            }

            Command::GenerateCover => {
                if self.active_tool != Tool::Cover {
                    return false;
                }
                self.cover_generate(cx);
                true
            }

            Command::OpenUpload => {
                if self.active_tool != Tool::Concat || self.concat_output.is_none() {
                    return false;
                }
                self.open_upload(cx);
                true
            }

            Command::ToggleHelp => {
                self.show_shortcuts = !self.show_shortcuts;
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Modifiers;

    fn keystroke(key: &str) -> Keystroke {
        Keystroke {
            modifiers: Modifiers::default(),
            key: key.to_string(),
            key_char: None,
        }
    }

    fn with(modifiers: Modifiers, key: &str) -> Keystroke {
        Keystroke {
            modifiers,
            key: key.to_string(),
            key_char: None,
        }
    }

    fn cmd() -> Modifiers {
        Modifiers {
            platform: true,
            ..Default::default()
        }
    }

    fn shift() -> Modifiers {
        Modifiers {
            shift: true,
            ..Default::default()
        }
    }

    fn alt() -> Modifiers {
        Modifiers {
            alt: true,
            ..Default::default()
        }
    }

    #[test]
    fn plain_keys_map_to_commands() {
        assert_eq!(resolve(&keystroke("left")), Some(Command::SeekBack));
        assert_eq!(resolve(&keystroke("right")), Some(Command::SeekForward));
        assert_eq!(resolve(&keystroke("space")), Some(Command::TogglePlayback));
        assert_eq!(resolve(&keystroke("j")), Some(Command::Rewind));
        assert_eq!(resolve(&keystroke("k")), Some(Command::Pause));
        assert_eq!(resolve(&keystroke("l")), Some(Command::FastForward));
        assert_eq!(resolve(&keystroke("f")), Some(Command::PullFrame));
        assert_eq!(resolve(&keystroke("i")), Some(Command::SetIn));
        assert_eq!(resolve(&keystroke("o")), Some(Command::SetOut));
        assert_eq!(resolve(&keystroke("escape")), Some(Command::Dismiss));
        assert_eq!(resolve(&keystroke("backspace")), Some(Command::Delete));
        assert_eq!(resolve(&keystroke("home")), Some(Command::SeekStart));
        assert_eq!(resolve(&keystroke("end")), Some(Command::SeekEnd));
    }

    #[test]
    fn modified_keys_are_distinct() {
        assert_eq!(resolve(&with(shift(), "left")), Some(Command::SeekBackFine));
        assert_eq!(
            resolve(&with(shift(), "right")),
            Some(Command::SeekForwardFine)
        );
        assert_eq!(resolve(&with(shift(), "b")), Some(Command::PrevBackground));
        assert_eq!(resolve(&with(cmd(), "1")), Some(Command::ToolCrop));
        assert_eq!(resolve(&with(cmd(), "2")), Some(Command::ToolConcat));
        assert_eq!(resolve(&with(cmd(), "3")), Some(Command::ToolCover));
        assert_eq!(resolve(&with(cmd(), "e")), Some(Command::Export));
        assert_eq!(resolve(&with(cmd(), "o")), Some(Command::AddFiles));
        // Ticket 06: the upload screen's own shortcut, guarded by the sheet test.
        assert_eq!(resolve(&with(cmd(), "u")), Some(Command::OpenUpload));
    }

    #[test]
    fn question_mark_opens_the_sheet() {
        assert_eq!(resolve(&with(shift(), "/")), Some(Command::ToggleHelp));
    }

    /// The cheat sheet must never advertise a command that has no keystroke.
    #[test]
    fn every_sheet_row_has_a_binding() {
        for tool in [Tool::Crop, Tool::Concat, Tool::Cover] {
            for section in sheet(tool) {
                assert!(
                    !section.entries.is_empty(),
                    "{} section is empty",
                    section.title
                );
                for entry in section.entries {
                    assert!(
                        !entry.keys().is_empty(),
                        "{} / {} has no keystroke",
                        section.title,
                        entry.label()
                    );
                }
            }
        }
    }

    #[test]
    fn unbound_and_blocked_combos_are_ignored() {
        assert_eq!(resolve(&keystroke("q")), None);
        // shift/primary variants that have no binding must not fall through.
        assert_eq!(resolve(&with(shift(), "space")), None);
        assert_eq!(resolve(&with(shift(), "j")), None);
        assert_eq!(resolve(&with(cmd(), "f")), None);
        // alt is reserved for the OS / dead keys.
        assert_eq!(resolve(&with(alt(), "left")), None);
        assert_eq!(resolve(&with(alt(), "s")), None);
        assert_eq!(resolve(&with(alt(), "k")), None);
    }
}

impl CropPreview {
    /// Modal cheat sheet, generated from [`BINDINGS`] so the keys shown are the
    /// keys that actually resolve.
    pub(crate) fn render_shortcuts(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let sections = sheet(self.active_tool);

        let mut card = div()
            .id("shortcuts-card")
            .w(px(520.0))
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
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
                            .child("Keyboard shortcuts"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("Esc or ? to close"),
                    ),
            );

        for section in sections {
            let mut rows = div()
                .flex()
                .flex_col()
                .child(div().text_xs().text_color(rgb(MUTED)).child(section.title));
            for entry in section.entries {
                rows = rows.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .py_1()
                        .border_b_1()
                        .border_color(rgb(0x23272d))
                        .child(div().text_sm().text_color(rgb(TEXT)).child(entry.label()))
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .bg(rgb(PANEL_ALT))
                                .border_1()
                                .border_color(rgb(BORDER))
                                .rounded_sm()
                                .text_xs()
                                .text_color(rgb(TEXT))
                                .child(entry.keys()),
                        ),
                );
            }
            card = card.child(rows);
        }

        div()
            .id("shortcuts-backdrop")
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
                this.show_shortcuts = false;
                cx.notify();
            }))
            .child(card)
            .into_any_element()
    }
}
