use std::path::{Path, PathBuf};

use crate::youtube::*;

// ---------------------------------------------------------------------------
// Playlists (ticket 05)
// ---------------------------------------------------------------------------

/// One playlist as the picker shows it: the title the editor reads, and the id
/// `playlistItems.insert` needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Playlist {
    pub(crate) id: String,
    pub(crate) title: String,
}

/// Where the picker's playlists are cached between runs, next to the OAuth
/// client and the category cache.
pub(crate) const PLAYLIST_CACHE_FILE: &str = "youtube-playlists.json";

/// `~/Library/Application Support/Video Cropper/youtube-playlists.json`, or
/// `None` when there is no home folder to cache under.
pub(crate) fn playlist_cache_path() -> Option<PathBuf> {
    support_dir().map(|dir| dir.join(PLAYLIST_CACHE_FILE))
}

/// `playlists.list?part=snippet&mine=true&maxResults=50` — one unit per page.
/// `pageToken` is only added when Google handed one back.
pub(crate) fn playlists_list_url(page_token: Option<&str>) -> String {
    let mut url = format!("{API_BASE}/playlists?part=snippet&mine=true&maxResults=50");
    if let Some(token) = page_token.map(str::trim).filter(|token| !token.is_empty()) {
        url.push_str(&format!("&pageToken={}", urlencode(token)));
    }
    url
}

/// One playlist out of an item of `playlists.list`; an entry without an id or a
/// title is not something the picker can show, so it is dropped.
pub(crate) fn parse_playlist(item: &serde_json::Value) -> Option<Playlist> {
    let id = item.get("id")?.as_str()?.trim();
    let title = item.pointer("/snippet/title")?.as_str()?.trim();
    if id.is_empty() || title.is_empty() {
        return None;
    }
    Some(Playlist {
        id: id.to_string(),
        title: title.to_string(),
    })
}

/// What one page of `playlists.list` holds: the playlists themselves and the
/// `nextPageToken` for the page after it, when there is one.
pub(crate) fn parse_playlists_page(json: &serde_json::Value) -> (Vec<Playlist>, Option<String>) {
    let playlists = json
        .get("items")
        .and_then(|items| items.as_array())
        .map(|items| items.iter().filter_map(parse_playlist).collect())
        .unwrap_or_default();
    let next = json
        .get("nextPageToken")
        .and_then(|token| token.as_str())
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_string);
    (playlists, next)
}

/// How many pages [`fetch_playlists`] follows before giving up. 50 titles per
/// page, so this is 1000 playlists — past any football channel, and a bound on
/// a `nextPageToken` that never stops coming.
const MAX_PLAYLIST_PAGES: usize = 20;

/// Every playlist the channel owns, page by page, one unit per page.
pub(crate) fn fetch_playlists<H: HttpTransport, S: TokenStore>(
    session: &mut AuthSession<H, S>,
) -> Result<Vec<Playlist>, YoutubeError> {
    let mut playlists = Vec::new();
    let mut page_token: Option<String> = None;
    for _ in 0..MAX_PLAYLIST_PAGES {
        let json = session.get_json(&playlists_list_url(page_token.as_deref()))?;
        let (page, next) = parse_playlists_page(&json);
        playlists.extend(page);
        match next {
            Some(token) => page_token = Some(token),
            None => return Ok(playlists),
        }
    }
    Ok(playlists)
}

/// The cached playlists, or `None` when the file is missing, unreadable or not
/// the shape [`write_cached_playlists`] wrote. A bad cache costs one Refresh,
/// and nothing else.
pub(crate) fn read_cached_playlists(path: Option<&Path>) -> Option<Vec<Playlist>> {
    let json = read_json_cache(path)?;
    let items = json.get("playlists")?.as_array()?;
    Some(items.iter().filter_map(parse_playlist).collect())
}

/// Remember the list so the picker opens without a call. A failure here costs
/// one extra call next launch, so it never fails the screen.
pub(crate) fn write_cached_playlists(path: Option<&Path>, playlists: &[Playlist]) {
    let items = playlists
        .iter()
        .map(|playlist| {
            serde_json::json!({
                "id": playlist.id,
                "snippet": { "title": playlist.title },
            })
        })
        .collect::<Vec<_>>();
    write_json_cache(path, &serde_json::json!({ "playlists": items }));
}

/// What one load of the picker produced: the titles to show, and — when the
/// network failed and the cache answered instead — the sentence to show above
/// them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PlaylistLoad {
    pub(crate) playlists: Vec<Playlist>,
    pub(crate) error: Option<String>,
}

/// The playlists the picker shows after an explicit **Refresh**: every page of
/// `playlists.list`, written back to the cache. When the call fails the cached
/// titles are still shown, with the reason, so a Refresh never empties the
/// picker. Opening the screen does not come through here (ticket 01: opening
/// touches no network); it reads [`read_cached_playlists`] instead.
pub(crate) fn refresh_playlists<H: HttpTransport, S: TokenStore>(
    session: &mut AuthSession<H, S>,
    cache_path: Option<&Path>,
) -> PlaylistLoad {
    let cached = read_cached_playlists(cache_path);
    match fetch_playlists(session) {
        Ok(playlists) => {
            write_cached_playlists(cache_path, &playlists);
            PlaylistLoad {
                playlists,
                error: None,
            }
        }
        Err(error) => PlaylistLoad {
            playlists: cached.unwrap_or_default(),
            error: Some(error.message()),
        },
    }
}

/// `POST playlistItems?part=snippet` — one unit, the only call that files the
/// video into a playlist. The privacy of the video is not touched here.
pub(crate) fn playlist_items_insert_url() -> String {
    format!("{API_BASE}/playlistItems?part=snippet")
}

/// The insert body: `snippet.playlistId` names the playlist, and the
/// `resourceId` names the video. No `status` object, so filing a video can never
/// publish it (spec "Traps": the video is `unlisted` by then).
pub(crate) fn playlist_items_insert_request(video_id: &str, playlist_id: &str) -> HttpRequest {
    let body = serde_json::json!({
        "snippet": {
            "playlistId": playlist_id,
            "resourceId": {
                "kind": "youtube#video",
                "videoId": video_id,
            },
        },
    });
    HttpRequest::post_json(playlist_items_insert_url(), &body)
}

/// A stale choice — the playlist was deleted, is not this channel's, or is not
/// a playlist anything can be filed into — is worth its own sentence: the video
/// is uploaded and visible, and what needs fixing is the picker.
pub(crate) fn playlist_step_error(response: &HttpResponse) -> YoutubeError {
    let error = api_error(response);
    let stale = matches!(
        &error,
        YoutubeError::Api {
            reason: Some(reason),
            ..
        } if matches!(
            reason.as_str(),
            "playlistNotFound" | "playlistItemsNotAccessible" | "playlistOperationUnsupported"
        )
    );
    if !stale {
        return error;
    }
    YoutubeError::PlaylistStep(
        "That playlist is no longer on this channel, so the video was not filed into it. \
         The upload itself worked — press Refresh in the playlist picker, choose another \
         playlist and use Retry finalize."
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::youtube::test_support::*;

    #[test]
    pub(crate) fn the_list_request_asks_for_the_channels_own_playlists() {
        let cache = playlists_cache("shape");
        let http = FakeHttp::new(vec![
            token_reply(),
            response(200, &page(&item("PL1", "Primer equipo"), None)),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));

        let load = refresh_playlists(&mut session, Some(&cache));

        assert_eq!(load.error, None);
        assert_eq!(
            load.playlists,
            vec![Playlist {
                id: "PL1".into(),
                title: "Primer equipo".into(),
            }]
        );
        let sent = session.http.sent();
        assert_eq!(sent.len(), 2, "one token call, then one page");
        assert_eq!(sent[1].method, "GET");
        assert_eq!(sent[1].url, playlists_list_url(None));
        assert_eq!(sent[1].header("Authorization"), Some("Bearer ya29.access"));
        assert_eq!(param(&sent[1], "part").as_deref(), Some("snippet"));
        assert_eq!(param(&sent[1], "mine").as_deref(), Some("true"));
        assert_eq!(param(&sent[1], "maxResults").as_deref(), Some("50"));
        assert_eq!(param(&sent[1], "pageToken"), None);
        let _ = std::fs::remove_file(&cache);
    }

    #[test]
    pub(crate) fn every_page_is_followed_until_the_token_runs_out() {
        let cache = playlists_cache("pages");
        let http = FakeHttp::new(vec![
            token_reply(),
            response(
                200,
                &page(
                    &format!(
                        "{},{}",
                        item("PL1", "Primer equipo"),
                        item("PL2", "Juvenil")
                    ),
                    Some("page two/=="),
                ),
            ),
            response(200, &page(&item("PL3", "Femenino"), None)),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));

        let load = refresh_playlists(&mut session, Some(&cache));

        assert_eq!(load.error, None);
        assert_eq!(
            load.playlists
                .iter()
                .map(|playlist| playlist.id.as_str())
                .collect::<Vec<_>>(),
            vec!["PL1", "PL2", "PL3"]
        );
        let sent = session.http.sent();
        assert_eq!(sent.len(), 3);
        assert_eq!(param(&sent[1], "pageToken"), None);
        // The token is url-encoded, so a token with `/` or `=` still travels.
        assert_eq!(param(&sent[2], "pageToken").as_deref(), Some("page two/=="));
        assert!(
            sent[2].url.contains("pageToken=page%20two%2F%3D%3D"),
            "{}",
            sent[2].url
        );
        let _ = std::fs::remove_file(&cache);
    }

    #[test]
    pub(crate) fn the_cached_titles_answer_without_a_call() {
        let cache = playlists_cache("cached");
        write_cached_playlists(
            Some(&cache),
            &[Playlist {
                id: "PL9".into(),
                title: "Alevín".into(),
            }],
        );
        // This is the whole open-the-screen path: read the cache, no session,
        // no token, no network (ticket 01).
        assert_eq!(
            read_cached_playlists(Some(&cache)),
            Some(vec![Playlist {
                id: "PL9".into(),
                title: "Alevín".into(),
            }])
        );
        let _ = std::fs::remove_file(&cache);
    }

    #[test]
    pub(crate) fn a_cache_that_cannot_be_read_is_no_cache_until_a_refresh_rewrites_it() {
        let cache = playlists_cache("corrupt");
        std::fs::write(&cache, "{not json at all").unwrap();
        assert_eq!(read_cached_playlists(Some(&cache)), None);

        let http = FakeHttp::new(vec![
            token_reply(),
            response(200, &page(&item("PL1", "Primer equipo"), None)),
        ]);
        let mut session = session(http, FakeStore::with("1//refresh"));
        let load = refresh_playlists(&mut session, Some(&cache));

        assert_eq!(load.error, None);
        assert_eq!(load.playlists.len(), 1);
        assert!(
            read_cached_playlists(Some(&cache)).is_some(),
            "the cache is rewritten"
        );
        let _ = std::fs::remove_file(&cache);
    }

    #[test]
    pub(crate) fn a_refresh_that_fails_still_shows_the_cached_titles_with_the_reason() {
        let cache = playlists_cache("refresh-fails");
        write_cached_playlists(
            Some(&cache),
            &[Playlist {
                id: "PL9".into(),
                title: "Alevín".into(),
            }],
        );
        let http = FakeHttp::new(vec![token_reply()]);
        let mut session = session(http, FakeStore::with("1//refresh"));

        let load = refresh_playlists(&mut session, Some(&cache));

        assert_eq!(load.playlists.len(), 1, "the picker is never emptied");
        assert!(
            load.error
                .as_deref()
                .is_some_and(|message| !message.is_empty()),
            "{:?}",
            load.error
        );
        let _ = std::fs::remove_file(&cache);
    }

    #[test]
    pub(crate) fn a_refresh_without_a_cache_and_without_a_network_says_so() {
        let cache = playlists_cache("no-cache");
        let http = FakeHttp::new(vec![]);
        let mut session = session(http, FakeStore::with("1//refresh"));

        let load = refresh_playlists(&mut session, Some(&cache));

        assert!(load.playlists.is_empty());
        assert!(load.error.is_some(), "a silent empty picker is a bug");
        assert_eq!(read_cached_playlists(Some(&cache)), None);
        let _ = std::fs::remove_file(&cache);
    }

    #[test]
    pub(crate) fn a_machine_without_a_home_folder_simply_caches_nothing() {
        // `None` is "no cache directory", never a relative path: writing into
        // the process's working directory is how state ends up in a repo.
        assert_eq!(read_cached_playlists(None), None);
        write_cached_playlists(
            None,
            &[Playlist {
                id: "PL1".into(),
                title: "Primer equipo".into(),
            }],
        );
        assert_eq!(read_cached_category(None), None);
        write_cached_category(None, "17");
    }

    #[test]
    pub(crate) fn the_insert_body_names_the_playlist_and_the_video() {
        let request = playlist_items_insert_request("vid-1", "PL1");

        assert_eq!(request.method, "POST");
        assert_eq!(
            request.url,
            "https://www.googleapis.com/youtube/v3/playlistItems?part=snippet"
        );
        assert_eq!(param(&request, "part").as_deref(), Some("snippet"));
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["snippet"]["playlistId"], "PL1");
        assert_eq!(body["snippet"]["resourceId"]["kind"], "youtube#video");
        assert_eq!(body["snippet"]["resourceId"]["videoId"], "vid-1");
        // Filing a video must never republish it (spec "Traps").
        assert!(body.get("status").is_none(), "{body}");
    }
}
