use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use gpui::Context;

use crate::app::CropPreview;
use crate::utils::parse_time_to_seconds;

impl CropPreview {
    pub(crate) fn start_export(&mut self, cx: &mut Context<Self>, output: PathBuf) {
        if self.video_path.is_none() {
            return;
        }
        let video = self.video_path.clone().unwrap();
        let crop = self.crop;
        let start = self.start;
        let duration = self.end - self.start;
        let export = self.export.clone();
        {
            let mut e = export.lock().unwrap();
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

        // Poll the worker's shared state on the GPUI foreground executor so the
        // progress bar and log panel animate while FFmpeg is running.
        let export_ui = self.export.clone();
        let view = cx.entity();
        cx.spawn(|_weak, async_cx: &mut gpui::AsyncApp| {
            let app = async_cx.clone();
            async move {
                loop {
                    let snapshot = { export_ui.lock().unwrap().clone() };
                    let done = snapshot.done;
                    let status = if let Some(err) = &snapshot.error {
                        format!("Error: {err}")
                    } else if done {
                        "Done".to_string()
                    } else {
                        "Processing...".to_string()
                    };
                    let ok = app
                        .update(|cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.processing = !done;
                                this.export_status = status;
                                cx.notify();
                            });
                        })
                        .is_ok();
                    if !ok || done {
                        break;
                    }
                    gpui::Timer::after(std::time::Duration::from_millis(250)).await;
                }
            }
        })
        .detach();

        std::thread::spawn(move || {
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
                Ok(c) => c,
                Err(e) => {
                    let mut st = export.lock().unwrap();
                    st.error = Some(e.to_string());
                    st.done = true;
                    return;
                }
            };

            let stderr = child.stderr.take().unwrap();
            let reader = BufReader::new(stderr);
            let mut out_time: Option<String> = None;
            for line in reader.lines().flatten() {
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
                            let prog = if duration > 0.0 {
                                (current / duration as f64).clamp(0.0, 1.0) as f32
                            } else {
                                0.0
                            };
                            let mut st = export.lock().unwrap();
                            st.progress = prog;
                            st.current_time = current as f32;
                            st.logs.push(format!("progress {value}"));
                            if st.logs.len() > 30 {
                                st.logs.remove(0);
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
                let mut st = export.lock().unwrap();
                st.logs.push(line);
                if st.logs.len() > 30 {
                    st.logs.remove(0);
                }
            }

            let exit = child.wait();
            let mut st = export.lock().unwrap();
            match exit {
                Ok(s) if s.success() => {
                    st.progress = 1.0;
                    st.status = "Done".into();
                    st.done = true;
                }
                Ok(s) => {
                    st.error = Some(format!("FFmpeg exited with code {:?}", s.code()));
                    st.done = true;
                }
                Err(e) => {
                    st.error = Some(e.to_string());
                    st.done = true;
                }
            }
        });
    }
}
