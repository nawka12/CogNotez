# Google Drive sync

CogNotez 5 syncs your notes through a "CogNotez Sync" folder in your Google Drive. It uses the `drive.file` permission, so it can only see files it created itself. You can also sync through any folder instead (Syncthing, Dropbox, Nextcloud): choose "A folder on this computer" in Settings → Sync.

## Coming from CogNotez 4
CogNotez 5 picks up the Google client file you imported in CogNotez 4. Open Settings → Sync, click **Connect Google account**, then **Turn on sync**. Do this on each computer. Notes that came from the same CogNotez 4 data merge without duplicates.

CogNotez 4's sync data isn't read by CogNotez 5 (it uses the new Sync v2 format). The Android app speaks Sync v2 from its v6 database onward; see "Android" below.

## First-time setup
CogNotez doesn't ship its own Google client yet, so you create one in your Google account (once, about five minutes).

1. In the [Google Cloud console](https://console.cloud.google.com/), create a project (any name) and enable the **Google Drive API** for it.
2. Under **Google Auth Platform** (the OAuth consent screen), choose user type **External**, fill in the app name and your email, and add yourself as a test user. Add the scopes `.../auth/drive.file`, `openid` and `email`.
3. Under **Clients** (Credentials), create an **OAuth client ID** of type **Desktop app**, then download its JSON file.
4. To stay signed in for more than 7 days, set the publishing status to **In production**. Google may show an "unverified app" warning when you sign in; it's your own project, so you can continue.
5. In CogNotez, open Settings → Sync and click **Import Google OAuth client file…**. Pick the JSON file.
6. Click **Connect Google account** and sign in in your browser.
7. Under "Where should notes sync to?" choose **Google Drive**. Optionally tick **Encrypt end-to-end** and set a passphrase. Then click **Turn on sync**.

On your other computers, import the same client file, connect the same Google account and turn on sync. If the sync location is encrypted, CogNotez asks for its passphrase.

## Android
`drive.file` lets an app see only the files created by its own Google Cloud project, so the Android app needs a client in the **same project** as your desktop client file:

1. In that project, under **Clients**, create an **OAuth client ID** of type **Android**: package name `com.kayfahaarukku.cognotez`, and the SHA-1 of the key that signs your APK (for the project's debug-signed builds: `keytool -list -v -keystore ~/.android/debug.keystore -storepass android` on the machine that built it).
2. In the app, open Settings → Sync, tap **Connect Google account**, then **Turn on sync**. If the sync location is encrypted, enter its passphrase.

The Android app syncs 10 seconds after it opens, 30 seconds after you stop editing, every 5 minutes while it's open, when you come back to it, and when you leave it with changes waiting.

## How it works
- **When:** 10 seconds after launch, 30 seconds after you stop editing, every 5 minutes, on **Sync now** (status bar or Ctrl+K), and before the app closes when changes are waiting.
- **Conflicts:** edits to different fields of a note merge by themselves. When the same note's text changed on two devices, one version stays and the other becomes a "conflicted copy" next to it, so nothing is lost. The banner lets you open the original, keep both, or move the copy to the Trash.
- **Encryption:** with end-to-end encryption, everything in Drive is encrypted before it leaves your computer, with a key protected by your passphrase. If you forget the passphrase, the synced copy can't be recovered; your local notes are unaffected.
- **Privacy:** notes go only to your own Drive. The Google sign-in token is stored with your system's keyring where available.

## Troubleshooting
- **"No Google OAuth client is set up yet":** import the client JSON (step 5).
- **Asked to reconnect every week:** the consent screen is still in "Testing"; set it to "In production" (step 4).
- **Sync paused: enter passphrase:** the location is encrypted; enter its passphrase in Settings → Sync.
- **Sync errors:** the status-bar chip and Settings → Sync show the last error. Disconnecting and reconnecting the Google account never deletes anything from Drive.

The protocol is specified in [docs/v5/sync-v2.md](docs/v5/sync-v2.md).
