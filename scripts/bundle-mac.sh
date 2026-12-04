#!/usr/bin/env bash
# Build "Video Cropper.app".
#
# Mirrors what Zed's script/bundle-mac does, minus the release plumbing:
#   * cargo-bundle assembles the bundle (no hand-rolled Contents/ tree)
#   * one arch per run; cargo-bundle could lipo several -t values into a
#     universal binary, but per-arch bundles keep the output path obvious
#   * ad-hoc signature by default, hardened runtime + timestamp when
#     MACOS_SIGNING_KEY names a Developer ID identity
#
# Usage: scripts/bundle-mac.sh [-d] [-o] [-t <target-triple>]
#   -d  debug build (bundle is not usable for release, skips nothing else)
#   -o  open the resulting .app
#   -t  target triple, e.g. aarch64-apple-darwin (default: host)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

MIN_CARGO_BUNDLE_MAJOR=0
MIN_CARGO_BUNDLE_MINOR=12

usage() {
    sed -n '11,14p' "$0" | sed 's/^# \{0,1\}//'
}

build_args=(--release)
target_dir=release
target_triple=""
open_result=false

while getopts 'dot:h' flag; do
    case "$flag" in
        d) target_dir=debug; build_args=() ;;
        o) open_result=true ;;
        t) target_triple="$OPTARG" ;;
        h) usage; exit 0 ;;
        *) usage; exit 64 ;;
    esac
done
shift $((OPTIND - 1))

if [[ "$(uname -s)" != "Darwin" ]]; then
    echo "macOS bundles can only be built on macOS" >&2
    exit 1
fi

# cargo-bundle >= 0.12 is required: the metadata schema used in Cargo.toml
# nests the macOS keys under [package.metadata.bundle.osx].
if ! command -v cargo-bundle >/dev/null; then
    echo "cargo-bundle not found. Install it with:" >&2
    echo "  cargo install cargo-bundle --locked" >&2
    exit 1
fi

version="$(cargo bundle --version 2>/dev/null | grep -oE '[0-9]+\.[0-9]+' | head -n 1)"
major="${version%%.*}"
minor="${version#*.}"
if [[ -z "$version" ]] ||
    ((major < MIN_CARGO_BUNDLE_MAJOR)) ||
    ((major == MIN_CARGO_BUNDLE_MAJOR && minor < MIN_CARGO_BUNDLE_MINOR)); then
    echo "cargo-bundle ${version:-unknown} is too old; >= ${MIN_CARGO_BUNDLE_MAJOR}.${MIN_CARGO_BUNDLE_MINOR} is required." >&2
    echo "  cargo install cargo-bundle --locked --force" >&2
    exit 1
fi

if [[ ! -f resources/AppIcon.icns || app-icon.png -nt resources/AppIcon.icns ]]; then
    scripts/make-icon.sh
fi

# Must match minimum_system_version in Cargo.toml, so the code that ships and
# the plist that advertises it agree. Rust's default here is 10.12, so this only
# needs bumping when a dependency starts requiring newer APIs.
export MACOSX_DEPLOYMENT_TARGET=11.0

if [[ -n "$target_triple" ]]; then
    build_args+=(--target "$target_triple")
fi

out_root="target"
if [[ -n "$target_triple" ]]; then
    out_root="target/$target_triple"
fi
app="$(pwd)/$out_root/$target_dir/bundle/osx/Video Cropper.app"

# cargo-bundle deletes and recreates the bundle, so an instance still running
# from it would be left with a wiped-out executable (Launch Services then
# refuses to reopen the app until it is re-registered). Ask it to quit first.
if running=$(pgrep -f "^${app}/Contents/MacOS/" || true); [[ -n "$running" ]]; then
    echo "Quitting Video Cropper (pid ${running//$'\n'/ }) before rebuilding"
    kill $running 2>/dev/null || true
    for _ in $(seq 1 30); do
        pgrep -f "^${app}/Contents/MacOS/" >/dev/null || break
        sleep 0.1
    done
fi

echo "Bundling Video Cropper.app (${target_dir}${target_triple:+, $target_triple})"
cargo bundle --format osx ${build_args[@]+"${build_args[@]}"}

if [[ ! -d "$app" ]]; then
    echo "cargo bundle did not produce $app" >&2
    exit 1
fi

# Sign last, after every resource and the binary are in place, exactly like
# Zed: nothing may modify the bundle afterwards or the seal breaks.
if [[ -n "${MACOS_SIGNING_KEY:-}" ]]; then
    codesign --force --deep --timestamp --options runtime \
        --entitlements resources/video-cropper.entitlements \
        --sign "$MACOS_SIGNING_KEY" "$app"
else
    echo "MACOS_SIGNING_KEY unset: signing ad-hoc (no hardened runtime, no notarization)"
    codesign --force --deep \
        --entitlements resources/video-cropper.entitlements \
        --sign - "$app"
fi
codesign --verify --deep --strict "$app"
echo "signature verified"

if [[ "$open_result" == true ]]; then
    open "$app"
fi

echo
echo "bundle: ${app}"
echo "note: ffmpeg/ffprobe/ffplay and (Cover tab) pipenv must exist on this machine"
