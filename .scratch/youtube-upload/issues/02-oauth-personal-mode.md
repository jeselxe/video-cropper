# 02: OAuth in Personal mode, token in the Keychain

**What to build:** An installed-app OAuth 2.0 flow for a Google Cloud project configured with the **Personal** user type, requesting `https://www.googleapis.com/auth/youtube.force-ssl` with PKCE. Opening the browser and receiving the code uses a loopback listener on `127.0.0.1` with an ephemeral port, which is the documented redirect shape for desktop apps. The refresh token is stored in the macOS Keychain (service `com.jesusgallego.video-cropper`, account `youtube`) and never written to disk in the repo or the bundle. The upload screen gains a **Sign in to YouTube** state that shows the connected channel and a **Disconnect** action. Client id/secret are read from the user's config file, not compiled in.

**Blocked by:** 01

**Status:** ready-for-agent

- [ ] The consent URL uses PKCE (`code_challenge`/`code_verifier`), `access_type=offline` and `prompt=consent` only where needed to obtain a refresh token.
- [ ] The loopback listener answers the redirect, validates the `state` value and rejects a mismatched one.
- [ ] The refresh token is written to and read from the Keychain; no token ever lands in a file under the repo or Application Support.
- [ ] An expired access token is refreshed silently before any API call.
- [ ] The screen names the authorised channel (from `channels.list?mine=true`) so the editor can see which account will receive the video.
- [ ] A missing or rejected client id produces a plain-language error with a pointer to the config file, not a panic.
- [ ] A `client_user_mismatch` error explains that Personal-mode clients only authorise the account that created the project.
