use serde::{Deserialize, Serialize};
use std::env;
use std::path::PathBuf;
use std::process::Command as StdCommand;
use tauri::api::process::{Command, CommandEvent};
use tauri::async_runtime;
use tauri::{AppHandle, Window};
use tokio::fs;

// Data Structures matching Plan Section 4.4
#[derive(Debug, Serialize, Deserialize)]
pub struct ClipSelection {
    start: f64,
    end: f64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CropArea {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ExportArgs {
    input_path: String,
    output_path: String,
    selection: ClipSelection,
    crop: CropArea,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ConcatArgs {
    input_paths: Vec<String>,
    output_path: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PreviewMetadata {
    duration: f64,
    width: u32,
    height: u32,
}

#[derive(Debug, Deserialize)]
struct FFprobeResponse {
    streams: Vec<FFprobeStream>,
    format: FFprobeFormat,
}

#[derive(Debug, Deserialize)]
struct FFprobeStream {
    width: Option<u32>,
    height: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct FFprobeFormat {
    duration: Option<String>,
}

/// Payload emitted on the `ffmpeg-progress` event.
#[derive(Serialize, Debug, Default, Clone)]
#[serde(rename_all = "camelCase")]
pub struct FfmpegProgress {
    pub progress: f64,
    pub current_time: f64,
    pub duration: f64,
    pub speed: Option<String>,
}

/// Keys FFmpeg writes to stderr for `-progress pipe:2`. Everything else on
/// stderr is a regular log line and gets forwarded to `ffmpeg-log`.
const PROGRESS_KEYS: [&str; 10] = [
    "frame",
    "fps",
    "stream_0_0_q",
    "bitrate",
    "total_size",
    "out_time_us",
    "out_time_ms",
    "out_time",
    "dup_frames",
    "speed",
];

fn is_progress_key(key: &str) -> bool {
    PROGRESS_KEYS.contains(&key) || key == "progress"
}

#[derive(Default)]
struct ProgressState {
    out_time: Option<String>,
    speed: Option<String>,
}

impl ProgressState {
    fn update(&mut self, key: &str, value: &str) {
        match key {
            "out_time" => self.out_time = Some(value.to_string()),
            "speed" => self.speed = Some(value.to_string()),
            _ => {}
        }
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

#[tauri::command]
pub async fn probe_video_metadata(path: String) -> Result<PreviewMetadata, String> {
    async_runtime::spawn_blocking(move || {
        let output = StdCommand::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=width,height:format=duration",
                "-of",
                "json",
                &path,
            ])
            .output()
            .map_err(|error| error.to_string())?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("ffprobe failed: {}", stderr.trim()));
        }

        let response: FFprobeResponse =
            serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;

        let stream = response
            .streams
            .first()
            .ok_or_else(|| "No video stream found in file.".to_string())?;

        let width = stream
            .width
            .ok_or_else(|| "Video width is unavailable.".to_string())?;
        let height = stream
            .height
            .ok_or_else(|| "Video height is unavailable.".to_string())?;
        let duration = response
            .format
            .duration
            .as_deref()
            .ok_or_else(|| "Video duration is unavailable.".to_string())?
            .parse::<f64>()
            .map_err(|error| error.to_string())?;

        Ok(PreviewMetadata {
            duration,
            width,
            height,
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn extract_preview_frame(
    path: String,
    time: f64,
    max_width: u32,
) -> Result<Vec<u8>, String> {
    async_runtime::spawn_blocking(move || {
        let timestamp = format!("{:.3}", time.max(0.0));
        let scale_filter = format!("scale={max_width}:-2:force_original_aspect_ratio=decrease");

        let output = StdCommand::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-ss",
                &timestamp,
                "-i",
                &path,
                "-frames:v",
                "1",
                "-vf",
                &scale_filter,
                "-q:v",
                "5",
                "-f",
                "image2pipe",
                "-vcodec",
                "mjpeg",
                "pipe:1",
            ])
            .output()
            .map_err(|error| error.to_string())?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("ffmpeg frame extraction failed: {}", stderr.trim()));
        }

        if output.stdout.is_empty() {
            return Err("ffmpeg produced an empty preview frame.".to_string());
        }

        Ok(output.stdout)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn concat_videos(window: Window, args: ConcatArgs) -> Result<String, String> {
    if args.input_paths.len() < 2 {
        return Err("Select at least two videos to concatenate.".to_string());
    }

    let mut list_file_path = env::temp_dir();
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_millis();
    list_file_path.push(format!("video-cropper-concat-{}.txt", timestamp));

    let concat_manifest = args
        .input_paths
        .iter()
        .map(|path| format!("file '{}'", path.replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join("\n");

    // Probing spawns one ffprobe per file, so keep it off the async runtime.
    let probe_paths = args.input_paths.clone();
    let total_duration = async_runtime::spawn_blocking(move || get_total_duration(&probe_paths))
        .await
        .unwrap_or(0.0);

    std::fs::write(&list_file_path, concat_manifest).map_err(|error| error.to_string())?;

    let list_file_str = list_file_path.to_string_lossy().to_string();
    let ffmpeg_args = vec![
        "-f",
        "concat",
        "-safe",
        "0",
        "-i",
        &list_file_str,
        "-c",
        "copy",
        "-y",
        "-loglevel",
        "info",
        "-progress",
        "pipe:2",
        "-nostats",
        &args.output_path,
    ];

    let command = Command::new("ffmpeg").args(ffmpeg_args);
    let (rx, _) = command.spawn().map_err(|e| e.to_string())?;

    async_runtime::spawn(async move {
        monitor_ffmpeg(
            window,
            rx,
            total_duration,
            "Successfully concatenated videos",
        )
        .await;

        let _ = std::fs::remove_file(&list_file_path);
    });

    Ok("Concatenation started".to_string())
}

#[tauri::command]
pub async fn process_video(window: Window, args: ExportArgs) -> Result<String, String> {
    println!("Processing video: {:?}", args);

    // 1. Construct FFmpeg arguments

    // FIX: Store generated strings in named variables
    let crop_filter = format!(
        "crop={}:{}:{}:{}",
        args.crop.width, args.crop.height, args.crop.x, args.crop.y
    );

    // FIX: Store these temporary strings
    let start_time_str = args.selection.start.to_string();
    let duration = args.selection.end - args.selection.start;
    let export_duration = duration.to_string();

    // Place -ss before -i (input seeking) so FFmpeg decodes only the
    // requested segment and emits output timestamps starting at 0.
    let ffmpeg_args = vec![
        "-ss",
        &start_time_str,
        "-i",
        &args.input_path,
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
        &args.output_path,
    ];

    // 2. Spawn Command
    let command = Command::new("ffmpeg").args(ffmpeg_args);

    let (rx, _) = command.spawn().map_err(|e| e.to_string())?;

    // 3. Monitor Progress (simplified)
    async_runtime::spawn(async move {
        monitor_ffmpeg(window, rx, duration, "Successfully processed video").await;
    });

    Ok("Processing started".to_string())
}

async fn monitor_ffmpeg(
    window: Window,
    mut rx: tauri::async_runtime::Receiver<CommandEvent>,
    total_duration: f64,
    success_message: &'static str,
) {
    let mut exit_code: Option<i32> = None;
    let mut command_error: Option<String> = None;

    let mut state = ProgressState::default();
    let mut in_progress_block = false;
    let mut last_emit = std::time::Instant::now();

    while let Some(event) = rx.recv().await {
        match event {
            CommandEvent::Stderr(line) => {
                let line = line.trim();

                // FFmpeg interleaves `-progress` key=value blocks with regular
                // log lines on stderr, separated by a `progress=` marker.
                let parsed = line.split_once('=').filter(|(key, _)| is_progress_key(key));

                match parsed {
                    Some((key, value)) => {
                        in_progress_block = true;
                        state.update(key, value);

                        if key == "progress" {
                            let current = state
                                .out_time
                                .as_deref()
                                .and_then(parse_time_to_seconds)
                                .unwrap_or(0.0);

                            let progress = if total_duration > 0.0 {
                                (current / total_duration).clamp(0.0, 1.0)
                            } else {
                                0.0
                            };

                            if value == "end" || last_emit.elapsed().as_millis() > 200 {
                                let payload = FfmpegProgress {
                                    progress,
                                    current_time: current,
                                    duration: total_duration,
                                    speed: state.speed.clone(),
                                };

                                let _ = window.emit("ffmpeg-progress", payload);
                                last_emit = std::time::Instant::now();
                            }

                            state.reset();
                            in_progress_block = false;
                        }
                    }
                    None if !in_progress_block && !line.is_empty() => {
                        let _ = window.emit("ffmpeg-log", line.to_string());
                    }
                    None => {}
                }
            }

            CommandEvent::Terminated(payload) => {
                exit_code = payload.code;
            }

            CommandEvent::Error(err) => {
                command_error = Some(err);
            }

            _ => {}
        }
    }

    if let Some(err) = command_error {
        let _ = window.emit("ffmpeg-error", format!("Tauri Command Error: {}", err));
    } else if let Some(code) = exit_code {
        if code == 0 {
            let _ = window.emit("ffmpeg-finished", success_message);
        } else {
            let _ = window.emit(
                "ffmpeg-error",
                format!("FFmpeg exited with error code: {}", code),
            );
        }
    } else {
        let _ = window.emit(
            "ffmpeg-error",
            "FFmpeg process finished without explicit status code.",
        );
    }
}

fn parse_time_to_seconds(time: &str) -> Option<f64> {
    let mut parts = time.split(':');
    let hours: f64 = parts.next()?.parse().ok()?;
    let minutes: f64 = parts.next()?.parse().ok()?;
    let seconds: f64 = parts.next()?.parse().ok()?;

    if parts.next().is_some() {
        return None;
    }

    Some(hours * 3600.0 + minutes * 60.0 + seconds.max(0.0))
}

fn get_duration(path: &str) -> Option<f64> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
            path,
        ])
        .output()
        .ok()?;

    output.stdout.trim().parse::<f64>().ok()
}

fn get_total_duration(files: &[String]) -> f64 {
    files.iter().filter_map(|f| get_duration(f)).sum()
}

#[tauri::command]
pub async fn generate_video_proxy(
    input_path: String,
    app_handle: AppHandle,
) -> Result<String, String> {
    let input = PathBuf::from(&input_path);

    // Validate input exists first
    if !input.exists() {
        return Err(format!("Input file not found: {}", input_path));
    }

    let cache_dir = app_handle
        .path_resolver()
        .app_local_data_dir()
        .ok_or("Failed to get app directory")?
        .join("video_previews");

    fs::create_dir_all(&cache_dir)
        .await
        .map_err(|e| format!("Cannot create cache dir: {}", e))?;

    let metadata = fs::metadata(&input)
        .await
        .map_err(|e| format!("Cannot read file metadata: {}", e))?;
    let modified = metadata.modified().map_err(|e| e.to_string())?;
    let modified_secs = modified
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let input_hash = format!("{:x}", md5::compute(&input_path));
    let output_path = cache_dir.join(format!("{}_{}.mp4", input_hash, modified_secs));

    if output_path.exists() {
        println!("Using existing proxy: {:?}", output_path);
        return Ok(output_path.to_str().unwrap().to_string());
    }

    println!("Starting FFmpeg transcoding...");
    println!("Input: {}", input_path);
    println!("Output: {:?}", output_path);

    let args = &[
        "-hwaccel",
        "videotoolbox",
        "-i",
        &input_path,
        "-c:v",
        "h264_videotoolbox", // Hardware encoder
        "-b:v",
        "2M", // Bitrate instead of CRF for hardware
        "-vf",
        "scale=-2:720",
        "-c:a",
        "aac",
        "-y",
        &output_path.to_str().unwrap(),
    ];
    // Run FFmpeg and capture both stdout and stderr
    // .args(&[
    //     "-i",
    //     &input_path,
    //     "-c:v",
    //     "libx264",
    //     "-preset",
    //     "ultrafast",
    //     "-crf",
    //     "28",
    //     "-vf",
    //     "scale=-2:720",
    //     "-c:a",
    //     "aac",
    //     "-b:a",
    //     "128k",
    //     "-movflags",
    //     "+faststart",
    //     "-pix_fmt",
    //     "yuv420p",
    //     "-y",
    //     output_path.to_str().unwrap(),
    // ])
    let output = tokio::process::Command::new("ffmpeg")
        .args(args)
        .output()
        .await
        .map_err(|e| {
            format!(
                "Failed to execute FFmpeg: {}. Is FFmpeg installed and in PATH?",
                e
            )
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        println!("FFmpeg stderr: {}", stderr);
        println!("FFmpeg stdout: {}", stdout);

        return Err(format!(
            "FFmpeg failed (code: {:?})\nStderr: {}\nStdout: {}",
            output.status.code(),
            stderr,
            stdout
        ));
    }

    // Verify output was created
    if !output_path.exists() {
        return Err("FFmpeg reported success but output file not found".to_string());
    }

    Ok(output_path.to_str().unwrap().to_string())
}

#[tauri::command]
pub async fn get_video_codec(input_path: String) -> Result<String, String> {
    let output = tokio::process::Command::new("ffprobe")
        .args(&[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
            &input_path,
        ])
        .output()
        .await
        .map_err(|e| e.to_string())?;

    println!("Codec output: {:?}", output);

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}
