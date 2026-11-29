use gpui::{Context, Keystroke};
use rfd::FileDialog;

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
    PlayPreview,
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
        command: Command::PlayPreview,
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
        Tool::Crop => "Space preview · F frame · I / O set in·out · ←/→ seek (⇧ fine) · ⌘E export",
        Tool::Concat => "⌘O add clips · ←/→ reorder · ↑/↓ select · ⌫ remove · ⌘E export sequence",
        Tool::Cover => "B background · S swap sides · T strict · G or ⌘E generate cover",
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
                    || self.cover_edit_field.is_some();
                self.cover_team_menu = None;
                self.cover_date_picker = false;
                self.cover_edit_field = None;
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
                    if let Some(out) = FileDialog::new().add_filter("MP4", &["mp4"]).save_file() {
                        self.start_export(cx, out);
                        true
                    } else {
                        false
                    }
                }
                Tool::Concat => {
                    if self.concat_files.len() < 2 {
                        return false;
                    }
                    self.export_concat(cx);
                    true
                }
                Tool::Cover => {
                    self.cover_generate(cx);
                    true
                }
            },

            Command::PlayPreview => {
                if self.video_path.is_some() {
                    self.play_external_preview();
                    true
                } else {
                    false
                }
            }

            Command::PullFrame => {
                if self.video_path.is_some() {
                    self.request_frame(self.current_time, cx);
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
                true
            }

            Command::SetOut => {
                if self.video_path.is_none() {
                    return false;
                }
                self.end = self.current_time.max(self.start + 0.25).min(self.duration);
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
                    0.0
                } else {
                    self.duration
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
        assert_eq!(resolve(&keystroke("space")), Some(Command::PlayPreview));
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
    }

    #[test]
    fn unbound_and_blocked_combos_are_ignored() {
        assert_eq!(resolve(&keystroke("q")), None);
        // shift/primary variants that have no binding must not fall through.
        assert_eq!(resolve(&with(shift(), "space")), None);
        assert_eq!(resolve(&with(cmd(), "f")), None);
        // alt is reserved for the OS / dead keys.
        assert_eq!(resolve(&with(alt(), "left")), None);
        assert_eq!(resolve(&with(alt(), "s")), None);
    }
}
