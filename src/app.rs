use chrono::Datelike;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui::{div, prelude::*, px, rgb, MouseButton, MouseMoveEvent, SharedString, Window};

use crate::model::*;
use crate::widgets;

pub(crate) struct CropPreview {
    pub(crate) active_tool: Tool,
    pub(crate) video_path: Option<SharedString>,
    pub(crate) video_w: f32,
    pub(crate) video_h: f32,
    pub(crate) crop: CropRect,
    pub(crate) start: f32,
    pub(crate) end: f32,
    pub(crate) duration: f32,
    pub(crate) current_time: f32,
    pub(crate) dropped_frames: u32,
    pub(crate) audio_status: crate::preview::AudioStatus,
    pub(crate) proxy_status: crate::preview::ProxyStatus,
    pub(crate) source_error: Option<String>,
    pub(crate) preview_quality: crate::preview::PreviewQuality,
    pub(crate) audio_muted: bool,
    pub(crate) volume: f32,
    pub(crate) frame_image: Option<Arc<gpui::RenderImage>>,
    pub(crate) engine: crate::preview::PreviewEngine,
    pub(crate) frame_polling: bool,
    pub(crate) processing: bool,
    pub(crate) export_status: String,
    pub(crate) export: Arc<Mutex<ExportState>>,
    pub(crate) drag_mode: DragMode,
    pub(crate) drag_last: Option<(f32, f32)>,
    pub(crate) scrubbing: bool,
    pub(crate) looping: bool,
    pub(crate) concat_files: Vec<PathBuf>,
    pub(crate) concat_durations: Vec<f32>,
    pub(crate) concat_selected: usize,
    pub(crate) concat_status: String,
    pub(crate) concat_exporting: bool,
    pub(crate) concat_output: Option<PathBuf>,
    pub(crate) concat_export: Arc<Mutex<ExportState>>,
    pub(crate) cover_teams: Vec<CoverTeam>,
    pub(crate) cover_backgrounds: Vec<String>,
    pub(crate) cover_home: usize,
    pub(crate) cover_away: usize,
    pub(crate) cover_home_score: u32,
    pub(crate) cover_away_score: u32,
    pub(crate) cover_competition: char,
    pub(crate) cover_matchday: u32,
    pub(crate) cover_date: String,
    pub(crate) cover_bg: usize,
    pub(crate) cover_strict: bool,
    pub(crate) cover_status: String,
    pub(crate) cover_generating: bool,
    pub(crate) cover_path: Option<PathBuf>,
    pub(crate) cover_team_menu: Option<bool>,
    pub(crate) cover_date_picker: bool,
    pub(crate) cover_calendar_month: chrono::NaiveDate,
    pub(crate) cover_edit_field: Option<u8>,
    pub(crate) show_upload: bool,
    pub(crate) upload_form: crate::upload::UploadForm,
    /// The playlist picker: the channel's titles, the choice and the last load's
    /// state. Cached in Application Support, so opening the screen is offline-safe.
    pub(crate) playlists: crate::upload::PlaylistPicker,
    /// Transfer state as the worker last published it; `None` until the first
    /// Start (or cancel/failure) — the screen shows no transfer block then.
    pub(crate) upload: Option<crate::upload::UploadState>,
    /// Cooperative cancel for the running transfer. A fresh flag per attempt.
    pub(crate) upload_cancel: crate::youtube::CancelFlag,
    /// YouTube connection as the upload screen last saw it; `None` until the
    /// first status check answers. Refreshed on open, never during a render.
    pub(crate) youtube_auth: Option<crate::youtube::AuthState>,
    /// Access-token cache plus Keychain handle, shared with the worker threads
    /// that talk to YouTube (tickets 02-06).
    pub(crate) youtube: crate::youtube::SharedAuth,
    pub(crate) show_shortcuts: bool,
}

impl CropPreview {
    pub(crate) fn new(
        cover_teams: Vec<CoverTeam>,
        cover_backgrounds: Vec<String>,
        cover_date: String,
    ) -> Self {
        let mut app = Self {
            active_tool: Tool::Crop,
            video_path: None,
            video_w: 0.0,
            video_h: 0.0,
            crop: CropRect {
                x: 0.0,
                y: 0.0,
                w: 100.0,
                h: 100.0,
            },
            start: 0.0,
            end: 10.0,
            duration: 10.0,
            current_time: 0.0,
            dropped_frames: 0,
            audio_status: crate::preview::AudioStatus::Silent,
            proxy_status: crate::preview::ProxyStatus::Unknown,
            source_error: None,
            preview_quality: crate::preview::PreviewQuality::Full,
            audio_muted: false,
            volume: 1.0,
            frame_image: None,
            engine: crate::preview::PreviewEngine::with_ports(
                Box::new(crate::preview::RealClock::new()),
                Box::new(crate::media::FfmpegFrameSource::new()),
                Box::new(crate::audio::CpalAudioSink::new()),
                Box::new(crate::proxy::FfmpegProxyBuilder::new()),
            ),
            frame_polling: false,
            processing: false,
            export_status: "Idle".into(),
            export: Arc::new(Mutex::new(ExportState::default())),
            drag_mode: DragMode::None,
            drag_last: None,
            scrubbing: false,
            looping: false,
            concat_files: Vec::new(),
            concat_durations: Vec::new(),
            concat_selected: 0,
            concat_status: "No clips".into(),
            concat_exporting: false,
            concat_output: None,
            concat_export: Arc::new(Mutex::new(ExportState::default())),
            cover_teams,
            cover_backgrounds,
            cover_home: 0,
            cover_away: 1,
            cover_home_score: 0,
            cover_away_score: 0,
            cover_competition: 'm',
            cover_matchday: 1,
            cover_date,
            cover_bg: 0,
            cover_strict: false,
            cover_status: "Ready".into(),
            cover_generating: false,
            cover_path: None,
            cover_team_menu: None,
            cover_date_picker: false,
            cover_calendar_month: chrono::Local::now()
                .date_naive()
                .with_day(1)
                .unwrap_or_else(|| chrono::Local::now().date_naive()),
            cover_edit_field: None,
            show_upload: false,
            upload_form: crate::upload::UploadForm::default(),
            playlists: crate::upload::PlaylistPicker::default(),
            upload: None,
            upload_cancel: crate::youtube::cancel_flag(),
            youtube_auth: None,
            youtube: crate::youtube::shared_auth(),
            show_shortcuts: false,
        };
        // An upload that was still moving when the app quit comes back as a
        // resumable session, so Concat offers Resume instead of a second upload.
        app.restore_upload_session();
        app
    }
}

impl gpui::Render for CropPreview {
    fn render(
        &mut self,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        let body = match self.active_tool {
            Tool::Crop => self.render_crop(window, cx),
            Tool::Concat => self.render_concat(cx),
            Tool::Cover => self.render_cover(cx),
        };
        let overlay: gpui::AnyElement = if self.show_upload {
            self.render_upload(cx)
        } else if self.show_shortcuts {
            self.render_shortcuts(cx)
        } else if self.cover_team_menu.is_some() {
            self.render_team_picker(cx)
        } else if self.cover_date_picker {
            self.render_date_picker(cx)
        } else {
            div().into_any_element()
        };

        let file_name = self
            .video_path
            .as_ref()
            .and_then(|p| std::path::Path::new(p.as_str()).file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("No source")
            .to_string();
        let export_progress = if self.concat_exporting {
            self.concat_export.lock().unwrap().progress
        } else {
            self.export.lock().unwrap().progress
        };
        let proxy_progress = match &self.proxy_status {
            crate::preview::ProxyStatus::Preparing { progress } => *progress as f32 / 100.0,
            _ => 0.0,
        };
        let progress = if self.processing || self.concat_exporting {
            export_progress
        } else {
            proxy_progress
        };

        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(BG))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                let (mx, my) = (f32::from(event.position.x), f32::from(event.position.y));
                if this.scrubbing {
                    this.scrub_to(mx, cx);
                    cx.notify();
                } else if this.drag_mode != DragMode::None {
                    this.apply_drag(mx, my);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.drag_mode = DragMode::None;
                    this.drag_last = None;
                    if this.scrubbing {
                        this.end_scrub(cx);
                    }
                    cx.notify();
                }),
            )
            .child(
                div()
                    .h(px(52.0))
                    .px_4()
                    .flex()
                    .items_center()
                    .justify_between()
                    .bg(rgb(PANEL))
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().w(px(18.0)).h(px(18.0)).bg(rgb(ACCENT)).rounded_sm())
                            .child(div().text_sm().text_color(rgb(TEXT)).child("VIDEO CROPPER"))
                            .child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .bg(rgb(PANEL_ALT))
                                    .rounded_sm()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child("LOCAL · FFMPEG"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .h_full()
                            .items_center()
                            .child(widgets::tab(
                                cx,
                                "Crop & Trim",
                                Tool::Crop,
                                self.active_tool,
                            ))
                            .child(widgets::tab(cx, "Concat", Tool::Concat, self.active_tool))
                            .child(widgets::tab(cx, "Cover", Tool::Cover, self.active_tool)),
                    ),
            )
            .child(div().flex_1().p_3().flex().flex_col().child(body))
            .child(
                div()
                    .h(px(3.0))
                    .w_full()
                    .bg(rgb(PANEL_ALT))
                    .child(div().h(px(3.0)).w(gpui::relative(progress)).bg(rgb(ACCENT))),
            )
            .child(
                div()
                    .h(px(28.0))
                    .px_4()
                    .flex()
                    .items_center()
                    .justify_between()
                    .bg(rgb(PANEL))
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(file_name)
                    .child(if self.processing {
                        format!("Exporting… {:.0}%", export_progress * 100.0)
                    } else if self.concat_exporting {
                        format!("Concatenating… {:.0}%", export_progress * 100.0)
                    } else if matches!(
                        self.proxy_status,
                        crate::preview::ProxyStatus::Preparing { .. }
                    ) {
                        self.proxy_status.label()
                    } else if let Some(error) = &self.source_error {
                        format!("Source error: {error}")
                    } else if let crate::preview::PreviewState::Error(message) = self.engine.state()
                    {
                        format!("Preview error: {message}")
                    } else if let Some(hint) = self
                        .upload
                        .as_ref()
                        .filter(|upload| upload.can_resume())
                        .map(crate::upload::UploadState::resume_hint)
                    {
                        hint
                    } else {
                        crate::keys::hint(self.active_tool).to_string()
                    }),
            )
            .child(overlay)
    }
}
