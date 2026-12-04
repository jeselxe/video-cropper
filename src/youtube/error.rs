use std::fmt;

use crate::youtube::*;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Everything that can go wrong talking to Google, each with the plain-language
/// copy the upload screen shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum YoutubeError {
    /// Missing or unusable client file.
    Config(String),
    /// Offline, DNS, TLS, socket.
    Network(String),
    /// Sign-in rejected, cancelled, or a token Google refused.
    Auth(String),
    /// No refresh token in the Keychain: the editor has not signed in yet. Its
    /// own variant because "not signed in" is a different screen state from a
    /// rejected sign-in, even though the same button fixes both.
    NotSignedIn,
    /// An API call came back non-2xx.
    Api {
        status: u16,
        message: String,
        reason: Option<String>,
    },
    /// The channel behind the token is not allowed to upload at all (no
    /// verified channel, or long uploads disabled). A channel problem, not a
    /// file or network one, so the screen can say which.
    Channel(String),
    /// The Keychain refused to read or write the refresh token.
    Keychain(String),
    /// The chosen playlist cannot take the video (deleted, not this channel's,
    /// unsupported). Its own variant so the sentence written for that case is
    /// never re-labelled as a network failure by the screen's failure mapper.
    PlaylistStep(String),
    /// The editor cancelled the transfer. Not a failure, so the screen says so
    /// in plain language instead of red.
    Cancelled,
}

impl YoutubeError {
    /// One plain-language sentence, safe to show in the status row.
    ///
    /// No status codes: "403" is not something an editor can act on, while
    /// Google's own message and reason name what the channel or playlist did
    /// wrong.
    pub(crate) fn message(&self) -> String {
        match self {
            YoutubeError::Config(message)
            | YoutubeError::Network(message)
            | YoutubeError::Auth(message)
            | YoutubeError::Keychain(message)
            | YoutubeError::Channel(message)
            | YoutubeError::PlaylistStep(message) => message.clone(),
            YoutubeError::NotSignedIn => {
                "Not signed in to YouTube. Sign in from the upload screen first.".into()
            }
            YoutubeError::Cancelled => {
                "The upload was cancelled. The file is still on disk.".into()
            }
            YoutubeError::Api {
                message, reason, ..
            } => match reason.as_deref() {
                Some("client_user_mismatch") => {
                    "This Google account is not the one that created the Cloud project. \
                     A Personal-mode OAuth client only authorises that single account \
                     (client_user_mismatch). Sign in with it, or switch the project to \
                     External in the Cloud console."
                        .into()
                }
                Some("invalid_client") | Some("unauthorized_client") => format!(
                    "Google rejected the app's client id or secret ({message}). Check {} \
                     against the OAuth client in your Cloud project.",
                    config_hint()
                ),
                Some("invalid_grant") => format!(
                    "Google no longer accepts the stored YouTube sign-in \
                     (invalid_grant: {message}). Disconnect and sign in again."
                ),
                Some(reason) => {
                    format!("YouTube refused the call ({reason}): {message}")
                }
                None => format!("YouTube refused the call: {message}"),
            },
        }
    }
}

impl fmt::Display for YoutubeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for YoutubeError {}

/// Build an [`YoutubeError::Api`] from a non-2xx response, digging the reason
/// out of both error shapes Google uses (`errors[].reason`, `details[].reason`).
pub(crate) fn api_error(response: &HttpResponse) -> YoutubeError {
    let parsed: Option<serde_json::Value> = serde_json::from_slice(&response.body).ok();
    let message = parsed
        .as_ref()
        .and_then(|json| json.pointer("/error/message"))
        .and_then(|value| value.as_str())
        .or_else(|| {
            parsed.as_ref().and_then(|json| {
                json.pointer("/error_description")
                    .and_then(|value| value.as_str())
            })
        })
        .map(|message| message.to_string())
        .unwrap_or_else(|| {
            let text = response.text();
            let text = text.trim();
            if text.is_empty() {
                "no explanation given".to_string()
            } else {
                text.to_string()
            }
        });
    YoutubeError::Api {
        status: response.status,
        message,
        reason: parsed.as_ref().and_then(error_reason),
    }
}

pub(crate) fn error_reason(json: &serde_json::Value) -> Option<String> {
    let array_reason = |pointer: &str| {
        json.pointer(pointer)?
            .as_array()?
            .iter()
            .find_map(|entry| entry.get("reason")?.as_str().map(str::to_string))
    };
    array_reason("/error/errors")
        .or_else(|| array_reason("/error/details"))
        .or_else(|| {
            json.get("error")
                .and_then(|value| value.as_str())
                .map(str::to_string)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::youtube::test_support::*;

    #[test]
    pub(crate) fn a_personal_mode_mismatch_explains_itself() {
        let error = api_error(&response(
            403,
            r#"{"error":{"code":403,"message":"The user is not authorized","errors":[{"reason":"client_user_mismatch","message":"mismatch"}]}}"#,
        ));
        let message = error.message();
        assert!(message.contains("Personal-mode"), "{message}");
        assert!(message.contains("client_user_mismatch"), "{message}");
    }

    #[test]
    pub(crate) fn a_rejected_client_points_at_the_config_file() {
        let error = api_error(&response(
            401,
            r#"{"error":"invalid_client","error_description":"Unauthorized"}"#,
        ));
        let message = error.message();
        assert!(message.contains("youtube-client.json"), "{message}");
    }

    #[test]
    pub(crate) fn an_api_error_keeps_the_message_when_it_is_not_json() {
        let error = api_error(&HttpResponse {
            status: 500,
            headers: Vec::new(),
            body: b"backend error".to_vec(),
        });
        assert_eq!(error.message(), "YouTube refused the call: backend error");
    }
}
