//! Fixtures shared by the YouTube tests: a fake transport, a fake token store,
//! a fake `security` command runner and the small reply builders.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::youtube::*;

pub(crate) struct FakeHttp {
    pub(crate) sent: Mutex<Vec<HttpRequest>>,
    /// The file bodies the uploader streamed, in order.
    pub(crate) files: Mutex<Vec<FileBody>>,
    pub(crate) replies: Mutex<VecDeque<HttpResponse>>,
}

impl FakeHttp {
    pub(crate) fn new(replies: Vec<HttpResponse>) -> Self {
        Self {
            sent: Mutex::new(Vec::new()),
            files: Mutex::new(Vec::new()),
            replies: Mutex::new(replies.into()),
        }
    }

    pub(crate) fn sent(&self) -> Vec<HttpRequest> {
        self.sent.lock().unwrap().clone()
    }

    pub(crate) fn files(&self) -> Vec<FileBody> {
        self.files.lock().unwrap().clone()
    }
}

impl HttpTransport for FakeHttp {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, YoutubeError> {
        self.sent.lock().unwrap().push(request.clone());
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| YoutubeError::Network("no canned reply left".into()))
    }

    /// No sockets in tests: the file body is recorded and the transfer is
    /// pretended to be instantaneous.
    fn send_file(
        &self,
        request: &HttpRequest,
        body: &FileBody,
        progress: &mut dyn FnMut(u64),
    ) -> Result<HttpResponse, YoutubeError> {
        self.sent.lock().unwrap().push(request.clone());
        self.files.lock().unwrap().push(body.clone());
        progress(0);
        progress(body.len);
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| YoutubeError::Network("no canned reply left".into()))
    }
}

pub(crate) struct FakeStore {
    pub(crate) token: Mutex<Option<String>>,
    pub(crate) writes: Mutex<Vec<String>>,
    pub(crate) cleared: Mutex<bool>,
}

impl FakeStore {
    pub(crate) fn empty() -> Self {
        Self {
            token: Mutex::new(None),
            writes: Mutex::new(Vec::new()),
            cleared: Mutex::new(false),
        }
    }

    pub(crate) fn with(token: &str) -> Self {
        let store = Self::empty();
        *store.token.lock().unwrap() = Some(token.to_string());
        store
    }
}

impl TokenStore for FakeStore {
    fn load(&self) -> Result<Option<String>, YoutubeError> {
        Ok(self.token.lock().unwrap().clone())
    }

    fn save(&self, refresh_token: &str) -> Result<(), YoutubeError> {
        *self.token.lock().unwrap() = Some(refresh_token.to_string());
        self.writes.lock().unwrap().push(refresh_token.to_string());
        Ok(())
    }

    fn clear(&self) -> Result<(), YoutubeError> {
        *self.token.lock().unwrap() = None;
        *self.cleared.lock().unwrap() = true;
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct FakeCommands {
    pub(crate) calls: Arc<Mutex<Vec<Vec<String>>>>,
    pub(crate) reply: Arc<CommandOutput>,
}

impl FakeCommands {
    pub(crate) fn new(status: i32, stdout: &str, stderr: &str) -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            reply: Arc::new(CommandOutput {
                status,
                success: status == 0,
                stdout: stdout.to_string(),
                stderr: stderr.to_string(),
            }),
        }
    }

    pub(crate) fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }
}

impl CommandRunner for FakeCommands {
    fn run(&self, program: &str, args: &[String]) -> Result<CommandOutput, String> {
        assert_eq!(program, "security");
        let mut call = vec![program.to_string()];
        call.extend(args.iter().cloned());
        self.calls.lock().unwrap().push(call);
        Ok((*self.reply).clone())
    }
}

pub(crate) fn response(status: u16, body: &str) -> HttpResponse {
    HttpResponse {
        status,
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: body.as_bytes().to_vec(),
    }
}

pub(crate) fn credentials() -> Credentials {
    Credentials {
        client_id: "client-id.apps.googleusercontent.com".into(),
        client_secret: "shhh".into(),
    }
}

pub(crate) fn session(http: FakeHttp, store: FakeStore) -> AuthSession<FakeHttp, FakeStore> {
    AuthSession::new(http, store, Box::new(|| Ok(credentials())))
}

pub(crate) fn param<'a>(request: &'a HttpRequest, key: &str) -> Option<String> {
    request
        .query()
        .into_iter()
        .find(|(existing, _)| existing == key)
        .map(|(_, value)| value)
}

pub(crate) fn form_param(request: &HttpRequest, key: &str) -> Option<String> {
    let body = String::from_utf8_lossy(&request.body).into_owned();
    parse_query(&body)
        .into_iter()
        .find(|(existing, _)| existing == key)
        .map(|(_, value)| value)
}

pub(crate) fn get(target: &str) -> String {
    format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
}

pub(crate) fn token_reply() -> HttpResponse {
    response(200, r#"{"access_token":"ya29.access","expires_in":3600}"#)
}

pub(crate) fn created_reply(body: &str) -> HttpResponse {
    HttpResponse {
        status: 201,
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: body.as_bytes().to_vec(),
    }
}

pub(crate) fn session_reply(uri: &str) -> HttpResponse {
    HttpResponse {
        status: 200,
        headers: vec![("Location".into(), uri.to_string())],
        body: Vec::new(),
    }
}

pub(crate) fn metadata() -> UploadMetadata {
    UploadMetadata {
        title: "Palencia 2-1 León · J5 · Masculina".into(),
        description: String::new(),
        category_id: DEFAULT_CATEGORY_ID.into(),
        visibility: Visibility::Unlisted,
    }
}

/// A file on disk to stream, cleaned up first so a rerun starts fresh.

pub(crate) fn video_file(name: &str, bytes: usize) -> PathBuf {
    let path = std::env::temp_dir().join(format!("vc-upload-{}-{name}.mp4", std::process::id()));
    std::fs::write(&path, vec![0x41u8; bytes]).unwrap();
    path
}

pub(crate) fn categories_cache(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("vc-category-{}-{name}.json", std::process::id()));
    let _ = std::fs::remove_file(&path);
    path
}

pub(crate) fn partial_reply(last_byte: u64) -> HttpResponse {
    HttpResponse {
        status: 308,
        headers: vec![("Range".into(), format!("bytes=0-{last_byte}"))],
        body: Vec::new(),
    }
}

/// A cover JPEG on disk: the file is never decoded here, only uploaded.
pub(crate) fn jpeg_file(name: &str, bytes: usize) -> PathBuf {
    let path = std::env::temp_dir().join(format!("vc-cover-{}-{name}.jpg", std::process::id()));
    let mut contents = vec![0xffu8, 0xd8, 0xff, 0xe0];
    contents.resize(bytes.max(4), 0x00);
    std::fs::write(&path, contents).unwrap();
    path
}

pub(crate) fn playlists_cache(name: &str) -> PathBuf {
    let path =
        std::env::temp_dir().join(format!("vc-playlists-{}-{name}.json", std::process::id()));
    let _ = std::fs::remove_file(&path);
    path
}

pub(crate) fn page(items: &str, next: Option<&str>) -> String {
    match next {
        Some(token) => format!(r#"{{"items":[{items}],"nextPageToken":"{token}"}}"#),
        None => format!(r#"{{"items":[{items}]}}"#),
    }
}

pub(crate) fn item(id: &str, title: &str) -> String {
    format!(r#"{{"kind":"youtube#playlist","id":"{id}","snippet":{{"title":"{title}"}}}}"#)
}

pub(crate) fn only_the_playlist_left(playlist_id: &str) -> FinalizePlan {
    FinalizePlan {
        applied: vec![FinalizeStep::Metadata, FinalizeStep::Thumbnail],
        playlist_id: Some(playlist_id.into()),
    }
}
