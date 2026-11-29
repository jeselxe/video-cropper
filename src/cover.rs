use std::path::PathBuf;
use std::process::Command;

use chrono::Datelike;
use gpui::{
    div, img, prelude::*, px, rgb, uniform_list, AnyElement, ClickEvent, Context, MouseButton,
};

use crate::app::CropPreview;
use crate::bg;
use crate::model::*;
use crate::utils::cover_dir;
use crate::widgets as w;

pub(crate) struct CoverOutcome {
    pub(crate) status: String,
    pub(crate) path: Option<PathBuf>,
}

struct CoverJob {
    dir: PathBuf,
    output_dir: PathBuf,
    home: String,
    away: String,
    home_score: String,
    away_score: String,
    matchday: String,
    date: String,
    competition: String,
    background: String,
    strict: bool,
}

fn render_cover(job: CoverJob) -> CoverOutcome {
    let mut cmd = Command::new("pipenv");
    cmd.current_dir(&job.dir).args([
        "run",
        "python",
        "cli.py",
        "-l",
        &job.home,
        "-v",
        &job.away,
        "-gl",
        &job.home_score,
        "-gv",
        &job.away_score,
        "-j",
        &job.matchday,
        "-f",
        &job.date,
        "-c",
        &job.competition,
        "-o",
        job.output_dir.to_str().unwrap_or("output"),
    ]);
    if !job.background.is_empty() {
        cmd.args(["-bg", &job.background]);
    }
    if job.strict {
        cmd.arg("--strict");
    }
    let mut result = cmd.output();
    if let Ok(out) = &result {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !out.status.success() && stderr.contains("No module named 'PIL'") {
            // First run on a fresh machine: prepare the copied renderer's venv.
            let _ = Command::new("pipenv")
                .current_dir(&job.dir)
                .args(["run", "pip", "install", "pillow"])
                .status();
            result = cmd.output();
        }
    }
    match result {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout).to_string();
            let path = stdout
                .lines()
                .find_map(|line| line.split("Portada generada: ").nth(1))
                .map(PathBuf::from)
                .map(|p| if p.is_absolute() { p } else { job.dir.join(p) });
            CoverOutcome {
                status: "Cover generated".into(),
                path,
            }
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            CoverOutcome {
                status: if stderr.trim().is_empty() {
                    "Cover generation failed".into()
                } else {
                    stderr.trim().to_string()
                },
                path: None,
            }
        }
        Err(err) => CoverOutcome {
            status: format!("Could not run pipenv: {err}"),
            path: None,
        },
    }
}

impl CropPreview {
    pub(crate) fn cover_move_bg(&mut self, dir: isize) {
        if self.cover_backgrounds.is_empty() {
            return;
        }
        let n = self.cover_backgrounds.len() as isize;
        self.cover_bg = ((self.cover_bg as isize + dir).rem_euclid(n)) as usize;
    }

    pub(crate) fn cover_generate(&mut self, cx: &mut Context<Self>) {
        if self.cover_generating {
            return;
        }
        if self.cover_teams.len() < 2 {
            self.cover_status = "Team registry unavailable".into();
            return;
        }
        let home = self.cover_teams[self.cover_home].key.clone();
        let away = self.cover_teams[self.cover_away].key.clone();
        if home == away {
            self.cover_status = "Home and away must differ".into();
            return;
        }
        let dir = cover_dir();
        let job = CoverJob {
            output_dir: dir.join("output"),
            dir,
            home,
            away,
            home_score: self.cover_home_score.to_string(),
            away_score: self.cover_away_score.to_string(),
            matchday: self.cover_matchday.to_string(),
            date: self.cover_date.clone(),
            competition: self.cover_competition.to_string(),
            background: self
                .cover_backgrounds
                .get(self.cover_bg)
                .cloned()
                .unwrap_or_default(),
            strict: self.cover_strict,
        };

        self.cover_generating = true;
        self.cover_status = "Generating cover…".into();

        bg::run(
            cx,
            move || render_cover(job),
            |this, outcome, _cx| {
                this.cover_generating = false;
                this.cover_status = outcome.status;
                if outcome.path.is_some() {
                    this.cover_path = outcome.path;
                }
            },
        );
    }

    /// Digits, backspace and escape while a score/matchday field is focused.
    /// Returns whether anything changed.
    pub(crate) fn apply_score_keystroke(&mut self, keystroke: &gpui::Keystroke) -> bool {
        let Some(field) = self.cover_edit_field else {
            return false;
        };
        let key = keystroke.key.as_str();
        if key == "escape" || key == "enter" || key == "return" {
            self.cover_edit_field = None;
            return true;
        }
        if key == "backspace" || key == "delete" {
            match field {
                0 => self.cover_home_score /= 10,
                1 => self.cover_away_score /= 10,
                _ => self.cover_matchday = (self.cover_matchday / 10).max(1),
            }
            return true;
        }
        // Shortcuts must not swallow digits: while editing, only digits count.
        let Some(text) = &keystroke.key_char else {
            return false;
        };
        let mut changed = false;
        for ch in text.chars() {
            if let Some(d) = ch.to_digit(10) {
                match field {
                    0 => {
                        self.cover_home_score =
                            self.cover_home_score.saturating_mul(10).saturating_add(d)
                    }
                    1 => {
                        self.cover_away_score =
                            self.cover_away_score.saturating_mul(10).saturating_add(d)
                    }
                    _ => {
                        self.cover_matchday =
                            self.cover_matchday.saturating_mul(10).saturating_add(d)
                    }
                }
                changed = true;
            }
        }
        changed
    }

    pub(crate) fn render_team_picker(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let home_menu = self.cover_team_menu.unwrap_or(true);
        let count = self.cover_teams.len();
        let list = uniform_list(
            "cover-team-list",
            count,
            cx.processor(
                move |this: &mut CropPreview, range: std::ops::Range<usize>, _window, cx| {
                    let mut rows = Vec::new();
                    for i in range {
                        let Some(team) = this.cover_teams.get(i) else {
                            continue;
                        };
                        let selected = if home_menu {
                            i == this.cover_home
                        } else {
                            i == this.cover_away
                        };
                        let city = team.city.clone().unwrap_or_default();
                        let logo_path = cover_dir().join("logos").join(&team.logo);
                        rows.push(
                            div()
                                .id(("team-option", i))
                                .h(px(44.0))
                                .px_2()
                                .flex()
                                .items_center()
                                .gap_2()
                                .bg(if selected { rgb(0x1f3a60) } else { rgb(PANEL) })
                                .hover(|s| s.bg(rgb(PANEL_ALT)))
                                .border_b_1()
                                .border_color(rgb(0x23272d))
                                .cursor_pointer()
                                .child(img(logo_path).w(px(26.0)).h(px(26.0)))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .text_sm()
                                                .text_color(rgb(TEXT))
                                                .child(team.name.clone()),
                                        )
                                        .child(div().text_xs().text_color(rgb(MUTED)).child(city)),
                                )
                                .on_click(cx.listener(
                                    move |this, _event: &ClickEvent, _window, cx| {
                                        if home_menu {
                                            this.cover_home = i;
                                        } else {
                                            this.cover_away = i;
                                        }
                                        this.cover_team_menu = None;
                                        cx.notify();
                                    },
                                )),
                        );
                    }
                    rows
                },
            ),
        )
        .h(px(300.0));

        div()
            .absolute()
            .top(px(150.0))
            .right(px(16.0))
            .w(px(360.0))
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .rounded_md()
            .p_2()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_sm().text_color(rgb(TEXT)).child(if home_menu {
                        "Home team"
                    } else {
                        "Away team"
                    }))
                    .child(w::button(cx, "Close", "cover-team-close", |t, _| {
                        t.cover_team_menu = None;
                    })),
            )
            .child(list)
            .into_any_element()
    }

    pub(crate) fn render_date_picker(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let month = self.cover_calendar_month;
        let selected = chrono::NaiveDate::parse_from_str(&self.cover_date, "%d/%m/%Y").ok();
        let first = month.with_day(1).unwrap_or(month);
        let offset = first.weekday().num_days_from_monday() as i64;
        let start = first - chrono::Duration::days(offset);
        let mut days = Vec::new();
        for i in 0..42 {
            let date = start + chrono::Duration::days(i);
            let in_month = date.month() == month.month() && date.year() == month.year();
            let is_selected = selected == Some(date);
            days.push(
                div()
                    .id(("calendar-day", i as usize))
                    .w(px(40.0))
                    .h(px(32.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(if is_selected {
                        rgb(ACCENT)
                    } else {
                        rgb(PANEL_ALT)
                    })
                    .text_xs()
                    .text_color(if is_selected {
                        rgb(0xffffff)
                    } else if in_month {
                        rgb(TEXT)
                    } else {
                        rgb(MUTED)
                    })
                    .child(date.day().to_string())
                    .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                        this.cover_date = date.format("%d/%m/%Y").to_string();
                        this.cover_date_picker = false;
                        cx.notify();
                    })),
            );
        }

        let weekdays = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
            .into_iter()
            .map(|d| div().w(px(40.0)).text_xs().text_color(rgb(MUTED)).child(d));

        div()
            .absolute()
            .inset_0()
            .bg(gpui::rgba(0x000000aa))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(340.0))
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .rounded_md()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(w::button(cx, "◀", "calendar-prev", |t, _| {
                                t.cover_calendar_month = t
                                    .cover_calendar_month
                                    .checked_sub_months(chrono::Months::new(1))
                                    .unwrap_or(t.cover_calendar_month)
                            }))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(TEXT))
                                    .child(month.format("%B %Y").to_string()),
                            )
                            .child(w::button(cx, "▶", "calendar-next", |t, _| {
                                t.cover_calendar_month = t
                                    .cover_calendar_month
                                    .checked_add_months(chrono::Months::new(1))
                                    .unwrap_or(t.cover_calendar_month)
                            })),
                    )
                    .child(div().flex().gap_1().children(weekdays))
                    .child(div().flex().flex_wrap().gap_1().children(days))
                    .child(div().flex().justify_end().child(w::button(
                        cx,
                        "Close",
                        "calendar-close",
                        |t, _| {
                            t.cover_date_picker = false;
                        },
                    ))),
            )
            .into_any_element()
    }

    pub(crate) fn render_cover(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let generating = self.cover_generating;
        let home_name = self
            .cover_teams
            .get(self.cover_home)
            .map(|t| t.name.clone())
            .unwrap_or_else(|| "Home".into());
        let away_name = self
            .cover_teams
            .get(self.cover_away)
            .map(|t| t.name.clone())
            .unwrap_or_else(|| "Away".into());
        let home_city = self
            .cover_teams
            .get(self.cover_home)
            .and_then(|t| t.city.clone())
            .unwrap_or_default();
        let away_city = self
            .cover_teams
            .get(self.cover_away)
            .and_then(|t| t.city.clone())
            .unwrap_or_default();
        let home_logo = self
            .cover_teams
            .get(self.cover_home)
            .map(|t| cover_dir().join("logos").join(&t.logo));
        let away_logo = self
            .cover_teams
            .get(self.cover_away)
            .map(|t| cover_dir().join("logos").join(&t.logo));

        let preview = if let Some(path) = &self.cover_path {
            div().child(img(path.clone()).w(px(640.0)).h(px(360.0)))
        } else {
            div()
                .w(px(640.0))
                .h(px(360.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(rgb(MUTED))
                .child(div().text_lg().text_color(rgb(TEXT)).child("No cover yet"))
                .child(
                    div()
                        .text_sm()
                        .child("Set the match details, then generate the 1280×720 cover."),
                )
        };

        let stage = div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgb(0x070809))
            .border_1()
            .border_color(rgb(BORDER))
            .rounded_md()
            .p_4()
            .child(
                div()
                    .w(px(640.0))
                    .h(px(360.0))
                    .bg(rgb(0x000000))
                    .overflow_hidden()
                    .child(preview),
            );

        let competition = if self.cover_competition == 'f' {
            "Femenina"
        } else {
            "Masculina"
        };
        let bg_name = self
            .cover_backgrounds
            .get(self.cover_bg)
            .cloned()
            .unwrap_or_else(|| "Default".into());

        let inspector = div()
            .w(px(360.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                w::panel()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(w::section_label("Match"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .id("cover-home-select")
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .px_2()
                                    .py_1()
                                    .bg(rgb(PANEL_ALT))
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .hover(|s| s.border_color(rgb(ACCENT)))
                                    .children(
                                        home_logo
                                            .clone()
                                            .map(|path| img(path).w(px(24.0)).h(px(24.0))),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(TEXT))
                                            .child(format!("{home_name}  ▾")),
                                    )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.cover_team_menu = Some(true);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(w::step_button(
                                        cx,
                                        "−",
                                        "cover-home-score-down",
                                        |t| {
                                            t.cover_home_score =
                                                t.cover_home_score.saturating_sub(1)
                                        },
                                    ))
                                    .child(
                                        div()
                                            .id("cover-home-score-input")
                                            .w(px(44.0))
                                            .h(px(28.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .bg(rgb(PANEL))
                                            .border_1()
                                            .border_color(if self.cover_edit_field == Some(0) {
                                                rgb(ACCENT)
                                            } else {
                                                rgb(BORDER)
                                            })
                                            .rounded_sm()
                                            .text_sm()
                                            .text_color(rgb(TEXT))
                                            .cursor_text()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _event, _window, cx| {
                                                    this.cover_edit_field = Some(0);
                                                    this.cover_home_score = 0;
                                                    cx.notify();
                                                }),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .text_color(rgb(0xffffff))
                                                    .child(self.cover_home_score.to_string()),
                                            ),
                                    )
                                    .child(w::step_button(cx, "+", "cover-home-score-up", |t| {
                                        t.cover_home_score += 1
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(if home_city.is_empty() {
                                "Home".into()
                            } else {
                                home_city
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .id("cover-away-select")
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .px_2()
                                    .py_1()
                                    .bg(rgb(PANEL_ALT))
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .hover(|s| s.border_color(rgb(ACCENT)))
                                    .children(
                                        away_logo
                                            .clone()
                                            .map(|path| img(path).w(px(24.0)).h(px(24.0))),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(TEXT))
                                            .child(format!("{away_name}  ▾")),
                                    )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.cover_team_menu = Some(false);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(w::step_button(
                                        cx,
                                        "−",
                                        "cover-away-score-down",
                                        |t| {
                                            t.cover_away_score =
                                                t.cover_away_score.saturating_sub(1)
                                        },
                                    ))
                                    .child(
                                        div()
                                            .id("cover-away-score-input")
                                            .w(px(44.0))
                                            .h(px(28.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .bg(rgb(PANEL))
                                            .border_1()
                                            .border_color(if self.cover_edit_field == Some(1) {
                                                rgb(ACCENT)
                                            } else {
                                                rgb(BORDER)
                                            })
                                            .rounded_sm()
                                            .text_sm()
                                            .text_color(rgb(TEXT))
                                            .cursor_text()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _event, _window, cx| {
                                                    this.cover_edit_field = Some(1);
                                                    this.cover_away_score = 0;
                                                    cx.notify();
                                                }),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .text_color(rgb(0xffffff))
                                                    .child(self.cover_away_score.to_string()),
                                            ),
                                    )
                                    .child(w::step_button(cx, "+", "cover-away-score-up", |t| {
                                        t.cover_away_score += 1
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(if away_city.is_empty() {
                                "Away".into()
                            } else {
                                away_city
                            }),
                    ),
            )
            .child(
                w::panel()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(w::section_label("Cover details"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(rgb(MUTED)).child("Competition"))
                            .child(w::button(cx, competition, "cover-competition", |t, _| {
                                t.cover_competition =
                                    if t.cover_competition == 'f' { 'm' } else { 'f' }
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(rgb(MUTED)).child("Matchday"))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(w::step_button(cx, "−", "cover-day-down", |t| {
                                        t.cover_matchday = t.cover_matchday.saturating_sub(1).max(1)
                                    }))
                                    .child(
                                        div()
                                            .id("cover-matchday-input")
                                            .w(px(44.0))
                                            .h(px(28.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .bg(rgb(PANEL))
                                            .border_1()
                                            .border_color(if self.cover_edit_field == Some(2) {
                                                rgb(ACCENT)
                                            } else {
                                                rgb(BORDER)
                                            })
                                            .rounded_sm()
                                            .text_sm()
                                            .text_color(rgb(TEXT))
                                            .cursor_text()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _event, _window, cx| {
                                                    this.cover_edit_field = Some(2);
                                                    this.cover_matchday = 1;
                                                    cx.notify();
                                                }),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .text_color(rgb(0xffffff))
                                                    .child(self.cover_matchday.to_string()),
                                            ),
                                    )
                                    .child(w::step_button(cx, "+", "cover-day-up", |t| {
                                        t.cover_matchday += 1
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(rgb(MUTED)).child("Date"))
                            .child(
                                div()
                                    .id("cover-date-select")
                                    .flex()
                                    .items_center()
                                    .px_2()
                                    .py_1()
                                    .bg(rgb(PANEL_ALT))
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .hover(|s| s.border_color(rgb(ACCENT)))
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(TEXT))
                                            .child(format!("{}  ▾", self.cover_date)),
                                    )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.cover_calendar_month =
                                            chrono::NaiveDate::parse_from_str(
                                                &this.cover_date,
                                                "%d/%m/%Y",
                                            )
                                            .ok()
                                            .and_then(|d| d.with_day(1))
                                            .unwrap_or_else(|| chrono::Local::now().date_naive());
                                        this.cover_date_picker = true;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(rgb(MUTED)).child("Background"))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(w::button(cx, "←", "cover-bg-prev", |t, _| {
                                        t.cover_move_bg(-1)
                                    }))
                                    .child(div().text_sm().text_color(rgb(TEXT)).child(bg_name))
                                    .child(w::button(cx, "→", "cover-bg-next", |t, _| {
                                        t.cover_move_bg(1)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(rgb(MUTED)).child("Strict"))
                            .child(w::button(
                                cx,
                                if self.cover_strict { "Sí" } else { "No" },
                                "cover-strict",
                                |t, _| t.cover_strict = !t.cover_strict,
                            )),
                    ),
            )
            .child(
                w::panel()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(w::section_label("Generate"))
                    .child(
                        div()
                            .id("cover-generate")
                            .h(px(36.0))
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(rgb(if generating { PANEL_ALT } else { ACCENT }))
                            .text_color(rgb(if generating { MUTED } else { 0xffffff }))
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(0x2f74e0)))
                            .child(if generating {
                                "Generating…"
                            } else {
                                "Generate cover"
                            })
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.cover_generate(cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child(self.cover_status.clone()),
                            )
                            .child(w::button(cx, "Open folder", "cover-open-folder", |_, _| {
                                let _ =
                                    Command::new("open").arg(cover_dir().join("output")).spawn();
                            })),
                    ),
            );

        div()
            .flex()
            .gap_3()
            .child(
                div().flex_1().flex().flex_col().gap_3().child(stage).child(
                    w::panel()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child("1280×720 JPEG · Pillow renderer · local teams and logos"),
                ),
            )
            .child(inspector)
            .into_any_element()
    }
}
