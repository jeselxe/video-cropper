use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use crate::export::stream_progress_from;
use crate::media::stream_filter;
use crate::model::ExportState;
use crate::preview::{ProxyBuilder, ProxyKey, ProxyRequest, ProxyStatus};

const PROXY_PREFIX: &str = "gpui-cropper-proxy-";
const PROXY_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

struct Session {
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
}

struct SharedStatus {
    generation: u64,
    status: ProxyStatus,
}

/// Production proxy builder: writes a 640x360 H.264/AAC file of the selected
/// range to the temp directory and reports progress through `ProxyStatus`.
pub(crate) struct FfmpegProxyBuilder {
    status: Arc<Mutex<SharedStatus>>,
    session: Option<Session>,
    dir: PathBuf,
}

impl FfmpegProxyBuilder {
    pub(crate) fn new() -> Self {
        let dir = std::env::temp_dir();
        sweep(&dir);
        Self {
            status: Arc::new(Mutex::new(SharedStatus {
                generation: 0,
                status: ProxyStatus::Unknown,
            })),
            session: None,
            dir,
        }
    }

    fn set_status(&self, status: ProxyStatus) {
        if let Ok(mut current) = self.status.lock() {
            current.status = status;
        }
    }

    fn path_for(&self, key: &ProxyKey) -> PathBuf {
        self.dir
            .join(format!("{PROXY_PREFIX}{:016x}.mp4", key.stable_hash()))
    }
}

impl ProxyBuilder for FfmpegProxyBuilder {
    fn start(&mut self, request: ProxyRequest) {
        self.cancel();
        let output = self.path_for(&request.key);
        if output
            .metadata()
            .map(|metadata| metadata.len() > 0)
            .unwrap_or(false)
        {
            self.set_status(ProxyStatus::Ready {
                path: output.display().to_string(),
            });
            return;
        }
        let generation = {
            let mut current = self.status.lock().unwrap();
            current.generation = current.generation.wrapping_add(1);
            current.status = ProxyStatus::Preparing { progress: 0 };
            current.generation
        };
        let stop = Arc::new(AtomicBool::new(false));
        let child = Arc::new(Mutex::new(None));
        let status = self.status.clone();
        let thread_stop = stop.clone();
        let thread_child = child.clone();
        let part = output.with_extension("mp4.part");
        thread::spawn(move || {
            run_build(
                request,
                output,
                part,
                status,
                generation,
                thread_stop,
                thread_child,
            )
        });
        self.session = Some(Session { stop, child });
    }

    fn cancel(&mut self) {
        if let Some(session) = self.session.take() {
            session.stop.store(true, Ordering::SeqCst);
            if let Ok(mut slot) = session.child.lock() {
                if let Some(child) = slot.as_mut() {
                    let _ = child.kill();
                }
            }
        }
        if let Ok(mut current) = self.status.lock() {
            current.generation = current.generation.wrapping_add(1);
            current.status = ProxyStatus::Cancelled;
        }
    }

    fn status(&self) -> ProxyStatus {
        self.status
            .lock()
            .map(|current| current.status.clone())
            .unwrap_or(ProxyStatus::Unknown)
    }
}

impl Drop for FfmpegProxyBuilder {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            session.stop.store(true, Ordering::SeqCst);
            if let Ok(mut slot) = session.child.lock() {
                if let Some(child) = slot.as_mut() {
                    let _ = child.kill();
                }
            }
        }
    }
}

fn run_build(
    request: ProxyRequest,
    output: PathBuf,
    part: PathBuf,
    status: Arc<Mutex<SharedStatus>>,
    generation: u64,
    stop: Arc<AtomicBool>,
    child_slot: Arc<Mutex<Option<Child>>>,
) {
    if stop.load(Ordering::SeqCst) {
        remove_part(&part);
        return;
    }
    let duration = (request.out_point - request.in_point).max(0.0);
    let filter = stream_filter(request.crop);
    let mut command = Command::new("ffmpeg");
    command
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-ss",
            &format!("{:.3}", request.in_point),
            "-i",
            &request.path,
            "-t",
            &format!("{duration:.3}"),
            "-vf",
            &filter,
            "-map",
            "0:v:0",
            "-map",
            "0:a:0?",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-crf",
            "26",
            "-g",
            "30",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-movflags",
            "+faststart",
            "-progress",
            "pipe:2",
            "-nostats",
            "-y",
        ])
        .arg(&part)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            set_status(
                &status,
                generation,
                ProxyStatus::Failed(format!("Could not start preview build: {error}")),
            );
            return;
        }
    };
    let Some(stderr) = child.stderr.take() else {
        set_status(
            &status,
            generation,
            ProxyStatus::Failed("Preview build returned no progress stream".into()),
        );
        let _ = child.kill();
        return;
    };
    if let Ok(mut slot) = child_slot.lock() {
        *slot = Some(child);
    } else {
        remove_part(&part);
        return;
    }
    if stop.load(Ordering::SeqCst) {
        if let Ok(mut slot) = child_slot.lock() {
            if let Some(mut child) = slot.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        remove_part(&part);
        set_status(&status, generation, ProxyStatus::Cancelled);
        return;
    }

    let mut state = ExportState {
        duration,
        ..Default::default()
    };
    stream_progress_from(BufReader::new(stderr), &mut state, &mut |snapshot| {
        let progress = (snapshot.progress * 100.0).clamp(0.0, 100.0) as u8;
        set_status(&status, generation, ProxyStatus::Preparing { progress });
    });

    let stopped = stop.load(Ordering::SeqCst);
    let child = child_slot.lock().ok().and_then(|mut slot| slot.take());
    if stopped {
        if let Some(mut child) = child {
            let _ = child.kill();
            let _ = child.wait();
        }
        remove_part(&part);
        set_status(&status, generation, ProxyStatus::Cancelled);
        return;
    }
    let success = child
        .map(|mut child| child.wait().map(|status| status.success()).unwrap_or(false))
        .unwrap_or(false);
    if success && part.exists() && std::fs::rename(&part, &output).is_ok() {
        set_status(
            &status,
            generation,
            ProxyStatus::Ready {
                path: output.display().to_string(),
            },
        );
        return;
    }
    remove_part(&part);
    let message = state
        .logs
        .last()
        .cloned()
        .unwrap_or_else(|| "Preview build failed".into());
    set_status(&status, generation, ProxyStatus::Failed(message));
}

fn set_status(status: &Arc<Mutex<SharedStatus>>, generation: u64, value: ProxyStatus) {
    if let Ok(mut current) = status.lock() {
        if current.generation == generation {
            current.status = value;
        }
    }
}

fn remove_part(part: &Path) {
    let _ = std::fs::remove_file(part);
}

fn sweep(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(PROXY_PREFIX) {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|metadata| metadata.modified()) else {
            continue;
        };
        let stale = now
            .duration_since(modified)
            .map(|age| age > PROXY_MAX_AGE)
            .unwrap_or(false);
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}
