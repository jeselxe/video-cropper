//! YouTube Data API client, split by job:
//!
//! - [`http`] — the transport seam (`HttpRequest`/`HttpResponse`) and the ureq
//!   implementation, including the streaming `PUT` that keeps memory bounded;
//! - [`encoding`] — the query-string, base64url and SHA-256 primitives;
//! - [`oauth`] — PKCE, the consent URL, the loopback redirect and the client
//!   file the editor owns;
//! - [`keychain`] — the refresh token in the macOS Keychain;
//! - [`error`] — [`YoutubeError`] and the plain-language copy it carries;
//! - [`session`] — the access-token cache, silent refresh, the 401 replay and
//!   the channel calls;
//! - [`transfer`] — resumable `videos.insert`, resume/probe and the category;
//! - [`finalize`] — `videos.update`, `thumbnails.set` and the retry plan;
//! - [`playlists`] — `playlists.list`/`playlistItems.insert` and their cache.
//!
//! Everything is re-exported here, so the rest of the app keeps using
//! `crate::youtube::…` and no call site had to learn about the split.

use std::time::Duration;

mod encoding;
mod error;
mod finalize;
mod http;
mod keychain;
mod oauth;
mod playlists;
mod session;
mod transfer;

#[cfg(test)]
mod test_support;

pub(crate) use encoding::*;
pub(crate) use error::*;
pub(crate) use finalize::*;
pub(crate) use http::*;
pub(crate) use keychain::*;
pub(crate) use oauth::*;
pub(crate) use playlists::*;
pub(crate) use session::*;
pub(crate) use transfer::*;

/// The one scope accepted by `videos.insert`, `videos.update`,
/// `thumbnails.set` and `playlistItems.insert`
/// (spec "Decisions" 4 — `youtube.upload` misses the last two).
pub(crate) const SCOPE: &str = "https://www.googleapis.com/auth/youtube.force-ssl";

const AUTH_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
const API_BASE: &str = "https://www.googleapis.com/youtube/v3";
const CALLBACK_PATH: &str = "/oauth2callback";

/// Keychain identity of the refresh token (ticket 02). The service is the
/// bundle identifier so the item is easy to find in Keychain Access.
pub(crate) const KEYCHAIN_SERVICE: &str = "com.jesusgallego.video-cropper";
pub(crate) const KEYCHAIN_ACCOUNT: &str = "youtube";

/// Name of the user's OAuth client file (see [`config_path`]).
const CONFIG_FILE: &str = "youtube-client.json";

/// How long the browser may take to come back with an authorization code.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Refresh an access token this long before it actually expires, so a call
/// that starts just before expiry never travels with a dead token.
const EXPIRY_MARGIN: u64 = 60;
