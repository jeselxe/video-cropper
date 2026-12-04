use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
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

/// Directory holding the cover renderer: `cli.py`, `teams.json`, `logos/`,
/// `background/` and the `output/` folder pipenv writes into.
///
/// In a `.app` the renderer is shipped read-only in `Contents/Resources`, but
/// pipenv needs a writable directory (it builds a `.venv` next to `cli.py`), so
/// the bundle's copy is seeded once into Application Support and reused after
/// that. Signing seals `Contents/Resources`, and anything written there would
/// invalidate the signature.
pub(crate) fn cover_dir() -> PathBuf {
    if let Some(bundled) = bundled_cover_renderer() {
        if let Some(installed) = install_cover_renderer(&bundled) {
            return installed;
        }
        return bundled;
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("cover-generator")
}

/// `Contents/Resources` of the enclosing `.app`, when the binary runs from one.
fn bundle_resources() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    // <App>.app/Contents/MacOS/<binary> -> <App>.app/Contents/Resources
    let resources = exe.parent()?.parent()?.join("Resources");
    resources.is_dir().then_some(resources)
}

fn bundled_cover_renderer() -> Option<PathBuf> {
    let dir = bundle_resources()?.join("cover-generator");
    dir.join("cli.py").is_file().then_some(dir)
}

/// `~/Library/Application Support/Video Cropper` — the one writable home on
/// macOS for state that is not a credential (caches, the upload record, the
/// seeded cover renderer).
///
/// `None` when the environment has no `HOME`: falling back to a relative path
/// would quietly write into the process's working directory instead, so callers
/// treat "no home" as "no cache" (see the `Option<&Path>` cache arguments).
pub(crate) fn support_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("Video Cropper"),
    )
}

fn install_cover_renderer(source: &Path) -> Option<PathBuf> {
    let target = support_dir()?.join("cover-generator");
    // Only seed once: from then on this is the user's copy, backgrounds and all.
    if !target.join("cli.py").is_file() {
        copy_dir_without_state(source, &target).ok()?;
    }
    // `cli.py -o output` expects the folder to exist.
    let _ = std::fs::create_dir_all(target.join("output"));
    Some(target)
}

fn copy_dir_without_state(from: &Path, to: &Path) -> std::io::Result<()> {
    const SKIP: [&str; 3] = [".venv", "output", "__pycache__"];
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if SKIP.iter().any(|skip| name.to_string_lossy() == *skip) {
            continue;
        }
        let source = entry.path();
        let target = to.join(&name);
        if entry.file_type()?.is_dir() {
            copy_dir_without_state(&source, &target)?;
        } else {
            std::fs::copy(&source, &target)?;
        }
    }
    Ok(())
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

/// Directories that hold `ffmpeg` / `ffprobe` / `ffplay` / `pipenv` on a normal
/// macOS setup but are missing from the `PATH` a Finder-launched app inherits
/// (`/usr/bin:/bin:/usr/sbin:/sbin`).
const GUI_PATH_FALLBACKS: [&str; 3] = ["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"];

/// Apps opened from Finder do not inherit the shell's `PATH`, so every
/// `Command::new("ffmpeg")` would fail. Append the usual locations when they
/// exist and are missing; existing entries keep their order, so `cargo run`
/// behaves exactly as before.
pub(crate) fn extend_path_for_gui_launch() {
    let current = std::env::var_os("PATH").unwrap_or_default();
    let extended = merge_path_dirs(&current, &GUI_PATH_FALLBACKS.map(Path::new));
    std::env::set_var("PATH", extended);
}

fn merge_path_dirs(current: &OsStr, extra: &[&Path]) -> OsString {
    let mut dirs: Vec<PathBuf> = std::env::split_paths(current).collect();
    for dir in extra {
        if dir.is_dir() && !dirs.iter().any(|existing| existing.as_path() == *dir) {
            dirs.push(dir.to_path_buf());
        }
    }
    std::env::join_paths(&dirs).unwrap_or_else(|_| current.to_os_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_path_dirs_appends_missing_dirs_after_existing_ones() {
        let extra = std::env::temp_dir();
        let merged = merge_path_dirs(OsStr::new("/usr/bin:/bin"), &[extra.as_path()]);
        let dirs: Vec<PathBuf> = std::env::split_paths(&merged).collect();

        assert_eq!(
            dirs.first().map(PathBuf::as_path),
            Some(Path::new("/usr/bin"))
        );
        assert_eq!(dirs.get(1).map(PathBuf::as_path), Some(Path::new("/bin")));
        assert_eq!(dirs.last().map(PathBuf::as_path), Some(extra.as_path()));
    }

    #[test]
    fn merge_path_dirs_skips_dirs_that_are_already_listed() {
        let extra = std::env::temp_dir();
        let current = std::env::join_paths([extra.as_path(), Path::new("/usr/bin")]).unwrap();
        let merged = merge_path_dirs(&current, &[extra.as_path()]);

        assert_eq!(merged, current);
    }

    #[test]
    fn merge_path_dirs_skips_dirs_that_do_not_exist() {
        let merged = merge_path_dirs(OsStr::new("/usr/bin"), &[Path::new("/no/such/dir")]);

        assert_eq!(merged, OsStr::new("/usr/bin"));
    }
}
