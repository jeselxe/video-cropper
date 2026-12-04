use std::path::Path;

use crate::upload::*;
use crate::youtube;

// ---------------------------------------------------------------------------
// Failure copy and recovery (ticket 06)
// ---------------------------------------------------------------------------

/// The one action a failure offers. Every case in the ticket maps to exactly
/// one of these, so the screen never shows a dead end or two competing fixes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Recovery {
    /// Network drop or a refusal worth repeating: pick the session up again.
    TryAgain,
    /// The bytes are up and the video exists: only the cheap finalize calls are
    /// left, so the retry re-runs the steps YouTube has not accepted.
    RetryFinalize,
    /// Google no longer accepts the sign-in.
    SignInAgain,
    /// The daily upload limit: only time helps.
    WaitForReset,
    /// The file is gone or unusable: export it again.
    ExportAgain,
    /// YouTube will not take a file this size: export a shorter one.
    ShorterFile,
    /// The channel itself cannot upload: fix it in Studio.
    FixChannel,
}

impl Recovery {
    /// The single button that follows the message. `resumable` picks the
    /// transfer wording: a session that survived a drop says Resume, a failure
    /// that never got a session says Try again.
    pub(crate) fn label(self, resumable: bool) -> &'static str {
        match self {
            Recovery::TryAgain if resumable => "Resume upload",
            Recovery::TryAgain => "Try the upload again",
            Recovery::RetryFinalize => "Retry finalize",
            Recovery::SignInAgain => "Sign in again",
            Recovery::WaitForReset => "Try again after the reset",
            Recovery::ExportAgain => "Export the sequence again",
            Recovery::ShorterFile => "Export a shorter sequence",
            Recovery::FixChannel => "Check the channel in Studio",
        }
    }

    /// Whether the state file is worth keeping: a network drop or an expired
    /// token leaves a session to resume, everything else does not.
    pub(crate) fn is_permanent(self) -> bool {
        matches!(
            self,
            Recovery::WaitForReset
                | Recovery::ExportAgain
                | Recovery::ShorterFile
                | Recovery::FixChannel
        )
    }
}

/// One failure, in plain language, with the one thing to do about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UploadFailure {
    pub(crate) message: String,
    pub(crate) recovery: Recovery,
}

impl UploadFailure {
    pub(crate) fn new(message: impl Into<String>, recovery: Recovery) -> Self {
        Self {
            message: message.into(),
            recovery,
        }
    }
}

/// The message for "the app could not reach Google", used by the network case
/// and by anything a socket failure surfaces as.
const NETWORK_MESSAGE: &str =
    "Could not reach YouTube. The connection dropped; the bytes YouTube already has are \
     kept, so resuming continues from where it stopped.";

/// The message for "Google will not take this sign-in any more".
const SIGN_IN_MESSAGE: &str =
    "Google no longer accepts the YouTube sign-in. Sign in again, then resume the upload.";

/// A quota refusal has to name the real limit: "quota exceeded" tells the
/// editor nothing about when the upload will work again.
const QUOTA_MESSAGE: &str =
    "The upload limit for this Cloud project is used up: Google counts 100 video uploads per \
     day, and 100 requests per minute. Trying again after midnight Pacific time works \
     because the daily count resets.";

/// Map a failed call to the one message and one action the ticket asks for.
/// Deliberately no status codes in the copy: "403" is not something an editor
/// can act on.
pub(crate) fn failure_for(error: &youtube::YoutubeError) -> UploadFailure {
    match error {
        youtube::YoutubeError::Network(_) => {
            UploadFailure::new(NETWORK_MESSAGE, Recovery::TryAgain)
        }
        // Its own variant, not a substring of the sign-in copy: matching on
        // wording is how a renamed sentence silently becomes the wrong failure.
        youtube::YoutubeError::NotSignedIn => UploadFailure::new(
            "Not signed in to YouTube. Sign in, then start the upload again.",
            Recovery::SignInAgain,
        ),
        youtube::YoutubeError::Auth(_) | youtube::YoutubeError::Keychain(_) => {
            UploadFailure::new(SIGN_IN_MESSAGE, Recovery::SignInAgain)
        }
        youtube::YoutubeError::Config(message) => {
            UploadFailure::new(message.clone(), Recovery::SignInAgain)
        }
        youtube::YoutubeError::Channel(message) => {
            UploadFailure::new(message.clone(), Recovery::FixChannel)
        }
        // A playlist step is a finalize failure, so the action is the cheap
        // retry, never a second transfer.
        youtube::YoutubeError::PlaylistStep(message) => {
            UploadFailure::new(message.clone(), Recovery::RetryFinalize)
        }
        youtube::YoutubeError::Cancelled => UploadFailure::new(
            "The upload was cancelled. The file is still on disk.",
            Recovery::TryAgain,
        ),
        youtube::YoutubeError::Api {
            status,
            message,
            reason,
        } => {
            let reason = reason.as_deref().unwrap_or_default();
            if *status == 401 || is_revoked_token(reason) {
                UploadFailure::new(SIGN_IN_MESSAGE, Recovery::SignInAgain)
            } else if is_quota(reason) {
                UploadFailure::new(QUOTA_MESSAGE, Recovery::WaitForReset)
            } else if is_channel_refusal(reason) {
                UploadFailure::new(
                    youtube::channel_not_eligible().message(),
                    Recovery::FixChannel,
                )
            } else if *status == 413 {
                UploadFailure::new(
                    "YouTube rejected the file as too large for one upload (the ceiling is \
                     256 GiB). Export a shorter sequence.",
                    Recovery::ShorterFile,
                )
            } else {
                UploadFailure::new(
                    format!("YouTube refused the upload: {message}"),
                    Recovery::TryAgain,
                )
            }
        }
    }
}

fn is_revoked_token(reason: &str) -> bool {
    matches!(reason, "authError" | "invalid_grant" | "invalid_token")
}

fn is_quota(reason: &str) -> bool {
    matches!(
        reason,
        "quotaExceeded"
            | "dailyLimitExceeded"
            | "userRateLimitExceeded"
            | "rateLimitExceeded"
            | "uploadLimitExceeded"
    )
}

fn is_channel_refusal(reason: &str) -> bool {
    matches!(
        reason,
        "youtubeSignupRequired"
            | "channelClosed"
            | "channelNotEligible"
            | "uploadNotEligible"
            | "notEligible"
    )
}

/// The file the record points at is gone (deleted, or moved between runs).
pub(crate) fn file_missing_failure(path: &Path) -> UploadFailure {
    UploadFailure::new(
        format!(
            "{} is no longer on disk, so the upload cannot continue. Export the sequence \
             again.",
            path.display()
        ),
        Recovery::ExportAgain,
    )
}

/// An empty file is not an upload either, and the fix is the same export run.
pub(crate) fn empty_file_failure(path: &Path) -> UploadFailure {
    UploadFailure::new(
        format!(
            "{} is empty, so there is nothing to upload. Export the sequence again.",
            path.display()
        ),
        Recovery::ExportAgain,
    )
}

/// YouTube's ceiling for one upload: 256 GiB, checked before a byte moves.
pub(crate) fn too_large_failure(total: u64) -> UploadFailure {
    UploadFailure::new(
        format!(
            "The file is {}, over the 256 GiB YouTube accepts for one upload. Export a \
             shorter sequence.",
            format_size(total)
        ),
        Recovery::ShorterFile,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_failure_has_one_plain_message_and_one_action() {
        let offline = failure_for(&youtube::YoutubeError::Network("dns".into()));
        assert_eq!(offline.recovery, Recovery::TryAgain);
        assert!(
            offline.message.starts_with("Could not reach YouTube"),
            "{}",
            offline.message
        );

        let revoked = failure_for(&youtube::YoutubeError::Api {
            status: 401,
            message: "Invalid Credentials".into(),
            reason: Some("authError".into()),
        });
        assert_eq!(revoked.recovery, Recovery::SignInAgain);
        assert!(
            revoked.message.contains("no longer accepts"),
            "{}",
            revoked.message
        );

        // Never signed in is not the same problem as a revoked token, even
        // though the fix is the same button. It has its own variant, so the
        // mapping never depends on the wording of a message.
        let signed_out = failure_for(&youtube::YoutubeError::NotSignedIn);
        assert_eq!(signed_out.recovery, Recovery::SignInAgain);
        assert!(
            signed_out.message.starts_with("Not signed in"),
            "{}",
            signed_out.message
        );

        // Quota has to name the real limit, not repeat Google's wording.
        let quota = failure_for(&youtube::YoutubeError::Api {
            status: 403,
            message: "The request cannot be completed because you have exceeded your quota.".into(),
            reason: Some("quotaExceeded".into()),
        });
        assert_eq!(quota.recovery, Recovery::WaitForReset);
        assert!(
            quota.message.contains("100 video uploads per day"),
            "{}",
            quota.message
        );
        assert!(!quota.message.to_lowercase().contains("quota exceeded"));
        assert!(!quota.message.contains("403"), "{}", quota.message);

        let missing = file_missing_failure(Path::new("/tmp/gone.mp4"));
        assert_eq!(missing.recovery, Recovery::ExportAgain);
        assert!(
            missing.message.contains("no longer on disk"),
            "{}",
            missing.message
        );

        let large = too_large_failure(300 * 1024 * 1024 * 1024);
        assert_eq!(large.recovery, Recovery::ShorterFile);
        assert!(large.message.contains("256 GiB"), "{}", large.message);

        let channel = failure_for(&youtube::channel_not_eligible());
        assert_eq!(channel.recovery, Recovery::FixChannel);
        assert!(
            channel.message.contains("cannot take uploads"),
            "{}",
            channel.message
        );
        assert!(!channel.message.contains("403"), "{}", channel.message);

        // A stale playlist is a step failure, not a network one: the sentence
        // written for it survives the mapping instead of becoming "could not
        // reach YouTube".
        let stale = failure_for(&youtube::YoutubeError::PlaylistStep(
            "That playlist is no longer on this channel.".into(),
        ));
        assert_eq!(stale.recovery, Recovery::RetryFinalize);
        assert_eq!(stale.message, "That playlist is no longer on this channel.");
        assert!(!stale.message.contains("reach YouTube"));

        // An unmapped refusal never leaks the status code into the copy.
        let other = failure_for(&youtube::YoutubeError::Api {
            status: 500,
            message: "backend error".into(),
            reason: None,
        });
        assert_eq!(other.recovery, Recovery::TryAgain);
        assert!(!other.message.contains("500"), "{}", other.message);
    }

    #[test]
    fn a_failure_offers_the_one_action_that_fits() {
        assert_eq!(Recovery::TryAgain.label(true), "Resume upload");
        assert_eq!(Recovery::TryAgain.label(false), "Try the upload again");
        assert_eq!(Recovery::SignInAgain.label(false), "Sign in again");
        assert_eq!(
            Recovery::WaitForReset.label(false),
            "Try again after the reset"
        );
        assert_eq!(
            Recovery::ExportAgain.label(false),
            "Export the sequence again"
        );
        assert_eq!(
            Recovery::ShorterFile.label(false),
            "Export a shorter sequence"
        );
        assert_eq!(
            Recovery::FixChannel.label(false),
            "Check the channel in Studio"
        );

        // Only the recoverable ones keep the state file.
        assert!(!Recovery::TryAgain.is_permanent());
        assert!(!Recovery::SignInAgain.is_permanent());
        for permanent in [
            Recovery::WaitForReset,
            Recovery::ExportAgain,
            Recovery::ShorterFile,
            Recovery::FixChannel,
        ] {
            assert!(permanent.is_permanent());
        }
    }
}
