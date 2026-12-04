use crate::youtube::*;

// ---------------------------------------------------------------------------
// Refresh-token storage (macOS Keychain)
// ---------------------------------------------------------------------------

/// Where the refresh token lives. Only ever the Keychain in the app.
pub(crate) trait TokenStore: Send {
    fn load(&self) -> Result<Option<String>, YoutubeError>;
    fn save(&self, refresh_token: &str) -> Result<(), YoutubeError>;
    fn clear(&self) -> Result<(), YoutubeError>;
}

pub(crate) struct CommandOutput {
    pub(crate) status: i32,
    pub(crate) success: bool,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

impl Clone for CommandOutput {
    fn clone(&self) -> Self {
        Self {
            status: self.status,
            success: self.success,
            stdout: self.stdout.clone(),
            stderr: self.stderr.clone(),
        }
    }
}

/// Shelling out to `/usr/bin/security` keeps the Keychain boundary testable and
/// avoids a native dependency.
pub(crate) trait CommandRunner: Send + Sync {
    fn run(&self, program: &str, args: &[String]) -> Result<CommandOutput, String>;
}

pub(crate) struct SystemCommands;

impl CommandRunner for SystemCommands {
    fn run(&self, program: &str, args: &[String]) -> Result<CommandOutput, String> {
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .map_err(|error| format!("could not run `{program}`: {error}"))?;
        Ok(CommandOutput {
            status: output.status.code().unwrap_or(-1),
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// `security` exits 44 when the item is simply not there, which is not an error.
const KEYCHAIN_ITEM_MISSING: i32 = 44;

/// Refresh token in the login Keychain: service `com.jesusgallego.video-cropper`,
/// account `youtube`. Nothing credential-shaped is ever written to a file.
pub(crate) struct KeychainStore<C: CommandRunner = SystemCommands> {
    runner: C,
    service: String,
    account: String,
}

impl KeychainStore<SystemCommands> {
    pub(crate) fn system() -> Self {
        Self::new(SystemCommands, KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT)
    }
}

impl<C: CommandRunner> KeychainStore<C> {
    pub(crate) fn new(runner: C, service: &str, account: &str) -> Self {
        Self {
            runner,
            service: service.to_string(),
            account: account.to_string(),
        }
    }

    fn run(&self, args: &[String]) -> Result<CommandOutput, YoutubeError> {
        self.runner
            .run("security", args)
            .map_err(YoutubeError::Keychain)
    }
}

pub(crate) fn item_missing(output: &CommandOutput) -> bool {
    output.status == KEYCHAIN_ITEM_MISSING || output.stderr.contains("could not be found")
}

impl<C: CommandRunner> TokenStore for KeychainStore<C> {
    fn load(&self) -> Result<Option<String>, YoutubeError> {
        let args = vec![
            "find-generic-password".to_string(),
            "-s".to_string(),
            self.service.clone(),
            "-a".to_string(),
            self.account.clone(),
            "-w".to_string(),
        ];
        let output = self.run(&args)?;
        if item_missing(&output) {
            return Ok(None);
        }
        if !output.success {
            return Err(YoutubeError::Keychain(format!(
                "macOS Keychain would not hand over the YouTube token: {}",
                output.stderr.trim()
            )));
        }
        let token = output.stdout.trim();
        Ok((!token.is_empty()).then(|| token.to_string()))
    }

    fn save(&self, refresh_token: &str) -> Result<(), YoutubeError> {
        // `-U` replaces an existing item, so re-signing in overwrites cleanly.
        let args = vec![
            "add-generic-password".to_string(),
            "-s".to_string(),
            self.service.clone(),
            "-a".to_string(),
            self.account.clone(),
            "-w".to_string(),
            refresh_token.to_string(),
            "-U".to_string(),
        ];
        let output = self.run(&args)?;
        if !output.success {
            return Err(YoutubeError::Keychain(format!(
                "macOS Keychain would not store the YouTube token: {}",
                output.stderr.trim()
            )));
        }
        Ok(())
    }

    fn clear(&self) -> Result<(), YoutubeError> {
        let args = vec![
            "delete-generic-password".to_string(),
            "-s".to_string(),
            self.service.clone(),
            "-a".to_string(),
            self.account.clone(),
        ];
        let output = self.run(&args)?;
        if item_missing(&output) {
            return Ok(());
        }
        if !output.success {
            return Err(YoutubeError::Keychain(format!(
                "macOS Keychain would not delete the YouTube token: {}",
                output.stderr.trim()
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::youtube::test_support::*;

    #[test]
    pub(crate) fn the_keychain_reads_the_stored_refresh_token() {
        let commands = FakeCommands::new(0, "1//refresh-token\n", "");
        let store = KeychainStore::new(commands.clone(), KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
        assert_eq!(store.load().unwrap().as_deref(), Some("1//refresh-token"));
        assert_eq!(
            commands.calls(),
            vec![vec![
                "security".to_string(),
                "find-generic-password".to_string(),
                "-s".to_string(),
                "com.jesusgallego.video-cropper".to_string(),
                "-a".to_string(),
                "youtube".to_string(),
                "-w".to_string(),
            ]]
        );
    }

    #[test]
    pub(crate) fn the_keychain_treats_a_missing_item_as_not_signed_in() {
        let commands = FakeCommands::new(44, "", "security: item not found");
        let store = KeychainStore::new(commands, KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
        assert_eq!(store.load().unwrap(), None);
    }

    #[test]
    pub(crate) fn the_keychain_saves_with_replace() {
        let commands = FakeCommands::new(0, "", "");
        let store = KeychainStore::new(commands.clone(), KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
        store.save("1//new-token").unwrap();
        assert_eq!(
            commands.calls(),
            vec![vec![
                "security".to_string(),
                "add-generic-password".to_string(),
                "-s".to_string(),
                "com.jesusgallego.video-cropper".to_string(),
                "-a".to_string(),
                "youtube".to_string(),
                "-w".to_string(),
                "1//new-token".to_string(),
                "-U".to_string(),
            ]]
        );
    }

    #[test]
    pub(crate) fn clearing_a_missing_token_is_not_an_error() {
        let commands = FakeCommands::new(44, "", "security: item not found");
        let store = KeychainStore::new(commands, KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
        store.clear().unwrap();
    }

    #[test]
    pub(crate) fn a_failing_keychain_command_is_plain_language() {
        let commands = FakeCommands::new(1, "", "security: SecKeychainItemCreate failed");
        let store = KeychainStore::new(commands, KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
        let error = store.save("1//token").unwrap_err();
        let message = error.message();
        assert!(message.contains("Keychain"), "{message}");
        assert!(message.contains("SecKeychainItemCreate"), "{message}");
    }
}
