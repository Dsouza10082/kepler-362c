# Kepler-362c

An English-first Rust desktop prototype for defensive security work on macOS and Windows. Kepler uses the Xtended session runtime and a local knowledge store. It accepts questions, reviews selected screen regions, checks pasted authentication logs and remembers public GitHub documents.

The sections below describe the macOS app. [Windows](#windows) lists what differs there and how to build it.

## Start

Open `~/Applications/Kepler-362c.app` on macOS 13 or later. Run one copy at a time. The first launch initializes the local databases and indexes. The floating mascot is the only window at login. There is no separate Dock or menu bar icon.

- Click the mascot to show or collapse the panel. Drag it to reposition it. Kepler saves the coordinates in macOS preferences and restores them on the next launch. When the saved display is unavailable the mascot returns to the primary display.
- Escape, Command+W and the panel's minus or close controls collapse the panel. Conversations and drafts stay in memory while the app runs.
- Right-click the mascot for Settings. Desktop controls include **Open at login**, **Reset position** and **Quit Kepler**. macOS also lists the registered app under Login Items. Quitting the app leaves the login setting unchanged.
- Use the gear to open Settings and test the connection. Enter sends a message and Shift+Enter adds a line. The plus button starts a new conversation. The latest saved session reopens automatically.

The mascot stays visible while you work. Its animation, status light and caption reflect the same state as the conversation window. A result received while the panel is closed remains visible until you reopen it. Preview any reaction in Settings.

| Ready | Analyzing | Working | Finding | Alert | Sign-in alert | Complete |
| --- | --- | --- | --- | --- | --- | --- |
| ![Ready](docs/states/0.png) | ![Analyzing](docs/states/1.png) | ![Working](docs/states/2.png) | ![Finding](docs/states/3.png) | ![Alert](docs/states/4.png) | ![Sign-in alert](docs/states/5.png) | ![Complete](docs/states/6.png) |

A sign-in alert reflects patterns in submitted logs. Kepler does not continuously monitor macOS logins.

The app reads the API key from macOS Keychain under service `ai.tacflow.kepler-362c` and account `Kepler`. Settings can save or remove the key. If the entry is missing, the app checks `KEPLER_API_KEY`. A rebuilt or differently signed executable may require Keychain authorization. Keep credentials out of prompts and repository files.

## Talk

Talk renders Markdown in messages, streaming answers and saved conversations. It supports headings, emphasis, links, lists, tables and code blocks with a copy button. Only HTTP and HTTPS links can open in the browser. Markdown does not load external images. Local command output keeps its original spacing.

### Paste an attachment

Copy one ordinary file from Finder, an image or an audio clip. In Talk, press **Command+V** or choose **Paste**. Review the file name, type, size and image thumbnail when available. Choose **×** to remove it. Enter your question and press **Send** or Enter to share the file with the remote service. Text copied on its own still pastes into the editor.

- The request accepts one file up to 16 MiB. A clipboard TIFF is converted to a PNG preview with the same limits as Screen. Files copied from Finder keep their original bytes, including any embedded metadata.
- Service support for each format and size can vary. If a clip uses a private clipboard format, copy the saved audio file from Finder.
- The attachment stays in memory until sent, replaced, removed or cleared by a new chat. After a failed upload you can retry or remove it. The local journal keeps the file name, question and response. The file bytes are never saved in the journal. Future model history omits that exchange.
- Attachments cannot authorize local actions. Remove the attachment before asking for a local action.

[Preview the Talk window](docs/talk.png)

### Examples

| Input | Result |
| --- | --- |
| A question | Streams an answer from the configured service |
| **Mac actions** | Shows how to open apps and lists the available commands |
| “Open Visual Studio Code” or “Abra o Monitor de Atividade” | Asks you to confirm the app before launching it |
| “How much disk space is free?” or “Como está a bateria?” | Shows local command output in Talk after confirmation |
| “Configure the sample project on my computer” or “Configure o projeto sample” | Offers a read-only setup check in Talk |
| “Run uptime in Terminal” or “Execute sw_vers no Terminal” | Asks you to confirm the command before sending it to a new Terminal window |
| `/learn https://github.com/rust-lang/rust` | Saves and selects the public README |
| `/learn https://github.com/OWNER/REPO/blob/main/docs/guide.md` | Saves one public Markdown document |
| `/sources` | Lists reference IDs, sources and revisions. An asterisk marks the selection |
| `/use ID` or `/use none` | Selects or clears the reference across conversations |
| `/review Failed password for demo` | Checks pasted lines locally for common failed sign-ins, direct root login and password authentication settings |

The GitHub client reads UTF-8 documents up to 128 KiB from the GitHub API without authentication or redirects. Use simple paths and a single branch or commit segment. Public rate limits apply. Kepler treats the text as quoted input. Learning adds persistent context without changing model weights. It never installs or executes downloaded code.

Talk recognizes direct requests in English and Portuguese using local phrase matching. Kepler asks macOS to resolve the app name when you send a request. Try the full Finder name if a nickname fails. Review the resolved app path before choosing **Confirm**, especially if you have multiple copies. A changed target requires fresh confirmation. The app receives no extra arguments. Paths, URLs and standalone executables are unsupported.

For command output in Talk, try “Run uptime” or “Mostre a versão do macOS”. The supported commands are `date`, `date -u`, `cal`, `uptime`, `sw_vers`, `df -h /`, `pmset -g batt`, `pwd`, `uuidgen` and `arch`. Talk runs these utilities directly from your home folder. The shortcuts `/mac`, `/open Notes` and `/run uptime` still work.

Add “in Terminal” or “no Terminal” to run the selected command in a new Terminal window. The confirmation shows the exact command and destination. macOS may ask for Automation access to Terminal. Kepler sends a fixed AppleScript template for the confirmed utility through the system automation bridge. User text and model output never enter the script. Output stays in Terminal. A handoff receipt only confirms dispatch. Opening Terminal on its own starts no command.

For a project check, select **Check Mac only** to run `sw_vers`, `arch` and `df -h /` locally. Or use **Choose folder…**, review the selected path and click **Check Mac and folder** to also check for common project files at the root. The name in your request is just a label. Kepler checks file names without opening their contents, changing the project, installing packages or executing setup instructions. A saved GitHub document is a reference, never a local checkout.

The log check is a narrow pattern counter. Review its findings against the original evidence. Redact sensitive details before pasting. Local commands and their results stay in the local journal and are omitted from model history. Screen questions never trigger local actions. Confirmations expire after a single use and cannot be replayed by a recovered session. Model answers and downloaded text never authorize desktop actions.

## Screen

Screen checks the current macOS permission without requesting access. When access is enabled, choose **Select region** and drag over the desired area. If access is off, choose **Open Screen Recording settings** and enable the installed copy of Kepler-362c. Use **+** to add it from `~/Applications` if needed. Return to Screen and choose **Check access again** or reopen Kepler if macOS asks.

You can also press **Control + Shift + Command + 4**, drag over an area, then choose **Paste screenshot**. This option works without granting screen access to Kepler. Review the preview before sending a question. Discard removes the preview. Capture uses the macOS region selector and a temporary directory. The preview is capped at 1920 pixels on its longest side. The selected image travels only with that request. The question and response remain in the journal. Avoid including secrets or unrelated windows.

## Data flow

- `xt-runtime` owns the session actor, durable admission, replay, knowledge pins, decision lifecycle and streamed deltas. The generation adapter returns text answers only. `xt-domain` defines events, revisions and tool contracts.
- `xt-model` constructs the chat payload. Kepler adapts the Xtended desktop SSE protocol for the supplied Postman collection. The client discovers the first available model from `/models` on the fixed HTTPS service and streams `/chat/completions`. The connection test also queries `/chat/status`.
- Ordinary questions send persona, training, up to six recent chat pairs within 12,000 bytes, and up to 12,000 bytes from the selected reference. Screen and Talk share the multipart fields `request` and `file` for screenshots and attachments.
- `xt-storage` initializes and opens the knowledge and sessions databases in `~/Library/Application Support/Kepler/kepler-362c/`. It verifies the embedded bridge by SHA-256. Keep both database files and their WAL directories together. The app uses OS permissions for local access. Data is stored without application-level encryption.
- Missing persona, training and tool entries are sealed and activated through the Xtended revision API. GitHub learning uses the originating session event, `LearningDraft`, `KnowledgeMutation::CreateLearning` and the durable outbox. A sealed, tool-free skill revision makes the document selectable. The confirmation reads “I saved revision 1 in my knowledge.” Identical content reuses the active revision. Changes move the active pointer with a revision check. The selected ID and UI preferences use TacSetting.
- The supplied PNG atlas, JSON timing and seven WAVs are embedded. The Rust client reads all 112 frames and plays one cue per state transition. Settings provides manual previews, mute, volume and reduced motion. The supplied web and Tauri examples remain reference assets.

## Build on macOS

Use Rust 1.100, Go 1.27.4 and Xcode Command Line Tools. The desktop app and packaging code are Rust. The upstream database engine is a Go executable built by `build.rs` and embedded as a separate bridge. No source checkout or Go installation is needed to launch the packaged app.

The tested checkout layout uses the following paths relative to this project.

| Dependency | Checkout | Revision tested |
| --- | --- | --- |
| Xtended Agent | `../../TACFLOW/xtended_agent` | `509e1d22e6b864251e26508b229e283adc1405b3` |
| Storage engine | `KEPLER_STORAGE_REPO` or the adjacent checkout selected by `build.rs` | `6799ca7e22e4d33ef46e9e88424d1ccac8623a47` |

Keep Cargo.lock. It retains the upstream SDK's exact dependency versions. The local checkout determines which storage sources are compiled. Builds never pull or edit those repositories.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
rustc --edition 2024 packaging/macos.rs -o target/package
target/package
codesign --verify --strict --verbose dist/Kepler-362c.app
open dist/Kepler-362c.app
```

For login registration, install the signed app in `~/Applications` and enable **Open at login** in Settings. The installed executable also supports `--enable-login`, `--disable-login` and `--login-status`. The app uses the system login item for the current user. It never silently re-enables a disabled item.

The default local build uses an ad hoc signature. macOS may require new authorization after a rebuild. If you have a signing certificate, set `KEPLER_SIGN_IDENTITY` to the same identity each time you run `target/package`. It has no Developer ID notarization. The packaging utility expects the default Cargo target directory.

The offline tests use temporary databases and the real storage bridge. To check a configured account, run `dist/Kepler-362c.app/Contents/MacOS/kepler-362c --check`. The optional `--smoke-test` uses temporary databases, sends a synthetic question and a solid red test image to the remote service, and imports the public Rust README. It consumes remote inference capacity.

## Windows

Windows 10 or 11 on x64. The mascot, Talk, Screen, Settings, the local knowledge store and the confirmations work as on macOS.

| Topic | On Windows |
| --- | --- |
| Start | Run the **Kepler-362c** Start menu shortcut. The app has no taskbar button |
| Keys | Ctrl+V pastes, Ctrl+W or Escape collapse the panel |
| API key | Windows Credential Manager, then `KEPLER_API_KEY` |
| Open at login | The current user's `Run` registry key. An entry disabled in Task Manager stays disabled |
| Open an app | Exact Start menu name, with a few English and Portuguese aliases. The confirmation shows the app ID |
| Commands | PowerShell equivalents of the macOS list. The confirmation shows the script that runs. **PC actions** lists them |
| Terminal | A new console window hosted by the default terminal. No automation permission is needed |
| Screen | **Select region** opens the Windows snipping overlay and takes the image it copies. It waits up to 45 seconds, because the overlay reports no cancellation. The image also stays on the clipboard and in the Snipping Tool history |
| Paste | One file from File Explorer, an image or a WAV clip. Text goes to the editor |
| Data | `%LOCALAPPDATA%\Kepler`, readable and writable by your user, SYSTEM and Administrators |

Known limits: the mascot does not follow you across virtual desktops, and with monitors that use different scaling its restored position can be off.

### Build on Windows

Use Rust 1.100.0 for `x86_64-pc-windows-gnu`, MinGW-w64 and Go 1.27.4. Visual Studio Build Tools are not needed. Windows needs two changes that are not in the upstream checkouts.

1. `..\..\TACFLOW\xtended_agent` on the `kepler-windows` branch. It ports `xt-storage` and `xt-runtime` to Windows and adds the `xt-platform` crate.
2. `..\..\TACFLOW\tac-db` created from the Xtended Windows engine tree and patches.

```powershell
.\scripts\prepare-windows.ps1 -TacdbRepo <tacdb clone>
cargo +1.100.0-x86_64-pc-windows-gnu test --workspace --locked
.\packaging\windows.ps1
```

`packaging\windows.ps1` builds the release, copies it to `%LOCALAPPDATA%\Programs\Kepler-362c` and creates the shortcut. The executable is not signed.
