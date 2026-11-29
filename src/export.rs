use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use gpui::Context;

use crate::app::CropPreview;
use crate::bg;
use crate::model::*;
use crate::utils::parse_time_to_seconds;

/// Drain ffmpeg's `-progress pipe:2` stream, updating `state` and publishing a
/// snapshot on every report line. Shared by the clip export and the concat
/// export so both drive the same progress bar.
pub(crate) fn stream_progress(
    child: &mut Child,
    state: &mut ExportState,
    report: &mut dyn FnMut(ExportState),
) {
    let Some(stderr) = child.stderr.take() else {
        return;
    };
    stream_progress_from(BufReader::new(stderr), state, report);
}

/// Same as [`stream_progress`], but over any progress stream. The proxy
/// builder keeps the child process killable while this reader drains stderr.
pub(crate) fn stream_progress_from(
    reader: impl BufRead,
    state: &mut ExportState,
    report: &mut dyn FnMut(ExportState),
) {
    let mut out_time: Option<String> = None;
    for line in reader.lines().map_while(Result::ok) {
        let line = line.trim().to_string();
        if line.is_empty() {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            match key {
                "out_time" => out_time = Some(value.to_string()),
                "progress" => {
                    let current = out_time
                        .as_deref()
                        .and_then(parse_time_to_seconds)
                        .unwrap_or(0.0);
                    state.current_time = current as f32;
                    state.progress = if state.duration > 0.0 {
                        (current / state.duration as f64).clamp(0.0, 1.0) as f32
                    } else {
                        0.0
                    };
                    push_log(&mut state.logs, format!("progress {value}"));
                    report(state.clone());
                }
                _ => {}
            }
            continue;
        }
        push_log(&mut state.logs, line);
        report(state.clone());
    }
}

fn push_log(logs: &mut Vec<String>, line: String) {
    logs.push(line);
    if logs.len() > 30 {
        logs.remove(0);
    }
}

/// Run ffmpeg with a crop filter, publishing progress snapshots as it goes.
/// Always runs on a worker thread — never call this from the UI thread.
fn run_ffmpeg(
    video: String,
    crop: CropRect,
    start: f32,
    duration: f32,
    output: PathBuf,
    report: &mut dyn FnMut(ExportState),
) {
    let mut state = ExportState {
        duration,
        status: "Starting...".into(),
        ..Default::default()
    };
    report(state.clone());

    let crop_filter = format!(
        "crop={}:{}:{}:{}",
        crop.w as u32, crop.h as u32, crop.x as u32, crop.y as u32
    );
    let start_time_str = format!("{start:.3}");
    let export_duration = format!("{duration:.3}");
    let mut child = match Command::new("ffmpeg")
        .args([
            "-ss",
            &start_time_str,
            "-i",
            video.as_str(),
            "-t",
            &export_duration,
            "-filter:v",
            &crop_filter,
            "-c:v",
            "libx264",
            "-c:a",
            "copy",
            "-y",
            "-loglevel",
            "info",
            "-progress",
            "pipe:2",
            "-nostats",
            output.to_str().unwrap_or("output.mp4"),
        ])
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            state.error = Some(e.to_string());
            state.status = "Error".into();
            state.done = true;
            report(state);
            return;
        }
    };

    stream_progress(&mut child, &mut state, report);

    match child.wait() {
        Ok(s) if s.success() => {
            state.progress = 1.0;
            state.status = "Done".into();
            state.done = true;
        }
        Ok(s) => {
            state.status = "Error".into();
            state.error = Some(format!("FFmpeg exited with code {:?}", s.code()));
            state.done = true;
        }
        Err(e) => {
            state.status = "Error".into();
            state.error = Some(e.to_string());
            state.done = true;
        }
    }
    report(state);
}

impl CropPreview {
    pub(crate) fn start_export(&mut self, cx: &mut Context<Self>, output: PathBuf) {
        if self.processing {
            return;
        }
        let Some(video) = self.video_path.as_ref().map(|v| v.to_string()) else {
            return;
        };
        let crop = self.crop;
        let start = self.start;
        let duration = self.end - self.start;
        {
            let mut e = self.export.lock().unwrap();
            e.progress = 0.0;
            e.current_time = 0.0;
            e.duration = duration;
            e.status = "Starting...".into();
            e.logs.clear();
            e.done = false;
            e.error = None;
        }
        self.processing = true;
        self.export_status = "Processing...".into();

        bg::run_streaming(
            cx,
            move |report| run_ffmpeg(video, crop, start, duration, output, report),
            |this, state: ExportState, _cx| {
                this.processing = !state.done;
                this.export_status = if let Some(err) = &state.error {
                    format!("Error: {err}")
                } else if state.done {
                    "Done".to_string()
                } else {
                    "Processing...".to_string()
                };
                if let Ok(mut export) = this.export.lock() {
                    *export = state;
                }
            },
        );
    }
}
