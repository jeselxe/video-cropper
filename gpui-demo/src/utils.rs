use std::path::PathBuf;
use std::process::Command;

use crate::model::CoverTeam;

pub(crate) fn format_time(seconds: f32) -> String {
    let total = seconds.max(0.0);
    let minutes = (total / 60.0).floor() as u32;
    let secs = total % 60.0;
    format!("{minutes:02}:{secs:05.2}")
}

pub(crate) fn parse_time_to_seconds(time: &str) -> Option<f64> {
    let mut parts = time.split(':');
    let hours: f64 = parts.next()?.parse().ok()?;
    let minutes: f64 = parts.next()?.parse().ok()?;
    let seconds: f64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(hours * 3600.0 + minutes * 60.0 + seconds.max(0.0))
}

pub(crate) fn probe_duration(path: &str) -> f32 {
    Command::new("ffprobe")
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
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<f32>().ok())
        .unwrap_or(5.0)
}

/// Remove temp artefacts this app left behind (crashes skip the normal
/// cleanup): preview frames and concat manifests older than `max_age`.
pub(crate) fn clean_stale_temp_files(max_age: std::time::Duration) {
    const PREFIXES: [&str; 3] = [
        "gpui-cropper-preview-",
        "gpui-concat-list-",
        "gpui-cropper-proxy-",
    ];
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !PREFIXES.iter().any(|prefix| name.starts_with(prefix)) {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        let stale = now
            .duration_since(modified)
            .map(|age| age > max_age)
            .unwrap_or(false);
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

pub(crate) fn cover_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(|p| p.join("cover-generator"))
        .unwrap_or_else(|| PathBuf::from("cover-generator"))
}

pub(crate) fn load_cover_teams() -> Vec<CoverTeam> {
    let path = cover_dir().join("teams.json");
    let mut teams: Vec<CoverTeam> = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    teams.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    teams
}

pub(crate) fn load_cover_backgrounds() -> Vec<String> {
    let dir = cover_dir().join("background");
    let mut files = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| {
                    let path = entry.path();
                    let ext = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp") {
                        path.file_name()
                            .and_then(|n| n.to_str())
                            .map(|n| n.to_string())
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    files.sort();
    files
}
