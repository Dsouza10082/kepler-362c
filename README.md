# Kepler-362c

An English-first Rust desktop prototype for defensive security work on macOS and Windows. Kepler uses the Xtended session runtime and a local knowledge store. It accepts questions, reviews selected screen regions, checks pasted authentication logs and remembers public GitHub documents and snapshots of local projects. It also runs any command you type and edits code in a folder you choose.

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

Talk renders Markdown in messages, streaming answers and saved conversations. It supports headings, emphasis, links, lists, tables and code blocks with a copy button. Only HTTP and HTTPS links can open in the browser. Markdown does not load external images. Local command output keeps its original spacing. Long paragraphs wrap within the panel. Wide tables scroll horizontally.

Press **Enter** to send and **Shift+Enter** for a new line. During a response, Enter adds another message to the queue. Each item keeps its own attachment and runs in submission order, even after a failed request. Choose **Review** and **×** to remove a waiting item. Quitting discards pending messages. Click the orange suggestion to fill the editor, then edit or send it. For a remote answer, Kepler requests one follow-up question with the answer in the same API call. It uses recent chat history and the selected reference. The **Next** suggestion stays separate from the answer. Kepler uses local rules for local tasks and older chats. The field stays clear when no useful suggestion is available.

**Reasoning** controls the next message in Talk and Screen. Choose **Off** (default), **Low**, **High** or **Maximum**. The app saves the preference. Each queued message keeps its submitted level. Higher levels allow a larger token budget and can take longer. Local actions run independently of this setting.

[See a project question, next step and reasoning selector](docs/local-project.png)

### Learn a local project

Type the folder path in Talk, as in `/learn ~/Code/demo`, “learn this ~/Code/demo” or “leia o diretório ~/Code/demo”. No folder chooser opens. Add a question after the path, as in “read ~/Code/demo and explain the parser”, and Kepler asks it once the folder is saved. To browse for the folder instead, choose **Learn project** or send `/learn local`, “Learn a local project” or “Aprenda um projeto local”. The app reads supported UTF-8 documentation, manifests and source code locally. It never runs project scripts. The Git repository chosen for creating branches is independent.

- Kepler respects project `.gitignore` rules and skips hidden entries, links, common build folders and common credential filenames. It filters some sensitive lines. These filters cannot detect every secret. Choose only material you can share with the configured service.
- A snapshot covers up to 256 files, up to 256 KiB per candidate, with a 16 MiB read budget and a 160 KiB serialized document budget. Large files may be represented by opening excerpts and selected declarations. For a large project, select a subfolder for more detail.
- Absolute paths, `~/`, `file://` links, quoted paths and names with spaces work. A wrong path stays in the editor with an explanation. macOS may ask once for access to Desktop, Documents or Downloads. Only a path in your own message is used, never one from an answer, an attachment or a reference.
- Reimport the same folder to refresh the snapshot. Identical saved content reuses its revision. Moving the folder creates a separate source. The app uses a digest of the canonical folder path for identity and stores relative file names.
- While selected, the project contributes ranked excerpts to remote questions, including Screen. The selection persists across chats and restarts. Use **Clear** or `/use none` to stop adding excerpts. Previous messages remain in the current conversation. Start a new chat after clearing the source to exclude those messages. Use `/sources` and `/use ID` to switch saved references.

### Paste an attachment

Copy one ordinary file from Finder, an image or an audio clip. In Talk, press **Command+V** or choose **Paste**. Review the file name, type, size and image thumbnail when available. Choose **×** to remove it. Enter your question and press **Send** or Enter to share the file with the remote service. Text copied on its own still pastes into the editor.

- The request accepts one file up to 16 MiB. A clipboard TIFF is converted to a PNG preview with the same limits as Screen. Files copied from Finder keep their original bytes, including any embedded metadata.
- Service support for each format and size can vary. If a clip uses a private clipboard format, copy the saved audio file from Finder. For WAV clips up to 60 seconds and 8 MiB, Kepler can include approximate sound activity intervals with the original audio. These intervals depend on pauses and background noise.
- The attachment stays in memory until sent, replaced, removed or cleared by a new chat. After a failed upload, Talk restores the file when the composer and queue are empty and Talk is active. Otherwise, paste the file again to retry. The local journal keeps the file name, question and response. The file bytes are never saved in the journal. Future model history omits that exchange.
- Attachments cannot authorize local actions. Remove the attachment before asking for a local action.

[Preview the Talk window](docs/talk.png)

### Examples

| Input | Result |
| --- | --- |
| A question | Streams an answer from the configured service |
| **Mac actions** | Shows how to open apps and lists the commands with a shortcut |
| `/run git log --oneline \| head` | Runs any command with zsh, on submission |
| “Run git status” or “Rode git status no Terminal” | Shows the exact command, then runs it after **Run** |
| `/code` or **Edit code** | Selects a folder where Kepler can propose edits and commands |
| `/code fix the failing test` | Selects the folder if needed, then starts the task |
| “Open Visual Studio Code” or “Abra o Monitor de Atividade” | Opens an installed app directly in standard locations |
| “How much disk space is free?” or “Como está a bateria?” | Shows the local result in Talk immediately |
| “Create branch demo/review” or “Crie uma branch demo/review” | Creates a branch at HEAD in the selected repository without checking it out or pushing |
| “Configure the sample project on my computer” or “Configure o projeto sample” | Offers a read-only setup check in Talk |
| “Run uptime in Terminal” or “Execute sw_vers no Terminal” | Sends the command with a shortcut directly to a new Terminal window |
| `/learn ~/Code/demo` or “learn this ~/Code/demo” | Saves a local snapshot of that folder |
| “Read ~/Code/demo and explain the parser” | Saves the snapshot, then answers the question |
| `/learn local` | Opens a folder chooser and saves a local snapshot |
| `/learn https://github.com/rust-lang/rust` | Saves and selects the public README |
| `/learn https://github.com/OWNER/REPO/blob/main/docs/guide.md` | Saves one public Markdown document |
| `/sources` | Lists reference IDs, sources and revisions. An asterisk marks the selection |
| `/use ID` or `/use none` | Selects or clears the reference across conversations |
| `/review Failed password for demo` | Checks pasted lines locally for common failed sign-ins, direct root login and password authentication settings |

The GitHub client reads UTF-8 documents up to 128 KiB from the GitHub API without authentication or redirects. Use simple paths and a single branch or commit segment. Public rate limits apply. Kepler treats the text as quoted input. Learning adds persistent context without changing model weights. It never installs or executes downloaded code.

Talk recognizes direct requests in English and Portuguese using local phrase matching. Kepler asks macOS to resolve the app name when you send a request. Try the full Finder name if a nickname fails. System apps and apps directly in `/Applications` launch on submission. For other locations, review the resolved path and choose **Confirm**. A changed target requires a new request. The app receives no extra arguments. Paths, URLs and standalone executables are unsupported.

### Run any command

Type `/run` followed by a command. Kepler passes it to `/bin/zsh` exactly as typed, so pipes, redirection and several lines work. It uses the environment of a new Terminal window, including the PATH set in `.zshrc`, read once when the app starts. Aliases and shell functions are not available. It runs with your user's permissions, on submission, without another prompt. The folder is the one selected with `/code`, or your home folder. A command found inside a sentence is shown for review first, because the words around it are easy to misread.

- Output and errors appear in Talk with the exit code and duration. Long output keeps its beginning and end.
- **Stop** ends the command and the processes it started, after up to two seconds for them to clean up. Quitting Kepler does the same. The limit is nine minutes.
- There is no keyboard input. For interactive programs and `sudo`, use `/run in terminal` followed by the command.
- Commands you type and their output stay out of model history.
- A sentence such as “Run the tests and fix the failures” goes to the model. Use `/run` when you mean the exact command.

### Edit code

Choose **Edit code** or type `/code`, then select the project folder. While it is shown beside the tabs, describe a change in Talk. Kepler reads files from the folder, then proposes edits, new files and commands. The review card shows the full diff and the exact command. **Apply**, **Run** or **Apply and run** carries it out. **Reject** or a new message discards it. After each result Kepler continues until it has nothing else to propose.

- File excerpts, files the model opens, and the output of approved commands go to the remote service. The model cannot open hidden files, `.env` variants, keys or files named like credentials by itself, and known key formats are replaced with `[redacted]`. This is a filter, not a guarantee. An approved command can read anything you can.
- Edits stay inside the folder, outside `.git`, and never follow links. If a file changed after the preview, nothing is written. There is no undo, so commit your work first.
- Attachments, Screen questions, file contents and command output never start an action. Every proposal needs a click and is used once.
- Use **×** beside the folder name to stop. New chats and app restarts clear it.

### Shortcuts

Some commands have names in English and Portuguese. For output in Talk, try “Run uptime” or “Mostre a versão do macOS”. The shortcuts cover `date`, `date -u`, `cal`, `uptime`, `sw_vers`, `df -h /`, `pmset -g batt`, `pwd`, `uuidgen` and `arch`. These run directly from your home folder. The shortcuts `/mac`, `/open Notes` and `/run uptime` still work.

Add “in Terminal” or “no Terminal” to run a command in a new Terminal window. macOS may ask for Automation access to Terminal. Kepler uses a fixed AppleScript. Your command is passed as an argument and never becomes part of the script. Model output is never sent to Terminal. Output stays in Terminal. A handoff receipt only confirms dispatch. Opening Terminal on its own starts no command.

For the first local branch in a chat, select the repository root in Finder. Selecting the folder immediately submits the branch request. Further branches use the folder shown beside the Talk and Screen tabs. Hover over the name for its path. Use **×** beside the repository to clear the selection for future requests. Queued requests retain their original target. New chats and app restarts clear the selection.

For a project check, select **Check Mac only** to run `sw_vers`, `arch` and `df -h /` locally. Or use **Choose folder…**, review the selected path and click **Check Mac and folder** to also check for common project files at the root. The name in your request is just a label. Kepler checks file names without opening their contents, changing the project, installing packages or executing setup instructions. A saved GitHub document is a reference, never a local checkout.

The log check is a narrow pattern counter. Review its findings against the original evidence. Redact sensitive details before pasting. Local commands and their results stay in the local journal and are omitted from model history. Screen questions never trigger local actions. Confirmations expire after a single use and cannot be replayed by a recovered session. Model answers and downloaded text never authorize an action. They can only fill the review card in a folder selected with `/code`.

## Screen

On macOS 14 or later, choose **Choose window** to select a single window in the system picker for a still preview. Kepler keeps the system picker active, reads the first complete frame from the selected window and stops the stream before creating the preview. It never requests audio or falls back to a separate screenshot request. A cancelled selection captures nothing. A frame timeout stops the stream after four seconds. If macOS reports direct access, **Select region** opens the area selector. Otherwise expand **Region capture options** to recheck access or open the relevant settings. Screen never requests blanket permission on tab entry.

You can also press **Control + Shift + Command + 4**, drag over an area, then choose **Paste screenshot**. This option works without granting screen access to Kepler. Review the preview before sending a question. Discard removes the preview. Capture uses the macOS region selector and a temporary directory. The preview is capped at 1920 pixels on its longest side. The selected image travels only with that request. The question and response remain in the journal. Avoid including secrets or unrelated windows.

## Data flow

- `xt-runtime` owns the session actor, durable admission, replay, knowledge pins, decision lifecycle and streamed deltas. The generation adapter returns text answers only. Kepler parses proposals from that text and applies them outside the model, after approval. `xt-domain` defines events, revisions and tool contracts.
- `xt-model` constructs the chat payload. Kepler adapts the Xtended desktop SSE protocol for the supplied Postman collection. The client discovers the first available model from `/models` on the fixed HTTPS service and streams `/chat/completions`. The connection test also queries `/chat/status`.
- Ordinary questions send persona, training, up to six recent chat pairs within 12,000 bytes, and up to 12,000 bytes from the selected reference. With a code folder selected, the limit is twelve pairs within 48,000 bytes, plus up to 12,000 bytes of excerpts and 32 KiB for each read. Screen and Talk share the multipart fields `request` and `file` for screenshots and attachments.
- `xt-storage` initializes and opens the knowledge and sessions databases in `~/Library/Application Support/Kepler/kepler-362c/`. It verifies the embedded bridge by SHA-256. Keep both database files and their WAL directories together. The app uses OS permissions for local access. Data is stored without application-level encryption.
- Missing persona, training and tool entries are sealed and activated through the Xtended revision API. GitHub and local project learning use the originating session event, `LearningDraft`, `KnowledgeMutation::CreateLearning` and the durable outbox. A sealed, tool-free skill revision makes the document selectable. The confirmation reads “I saved revision 1 in my knowledge.” Identical content reuses the active revision. Changes move the active pointer with a revision check. The selected ID and UI preferences use TacSetting.
- The supplied PNG atlas, JSON timing and seven WAVs are embedded. The Rust client reads all 112 frames and plays one cue per state transition. Settings provides manual previews, mute, volume and reduced motion. The supplied web and Tauri examples remain reference assets.

## Build on macOS

Use Rust 1.100, Go 1.27.4 and Xcode Command Line Tools. The desktop app and packaging code are Rust. The ScreenCaptureKit dependency builds its native bridge using the Swift toolchain in the Command Line Tools. The upstream database engine is a Go executable built by `build.rs` and embedded as a separate bridge. No source checkout or Go installation is needed to launch the packaged app.

The tested checkout layout uses the following paths relative to this project.

| Dependency | Checkout | Revision tested |
| --- | --- | --- |
| Xtended Agent | `../../TACFLOW/xtended_agent` | `509e1d22e6b864251e26508b229e283adc1405b3` |
| Storage engine | `KEPLER_STORAGE_REPO` or the adjacent checkout selected by `build.rs` | `6799ca7e22e4d33ef46e9e88424d1ccac8623a47` |

Keep Cargo.lock. It retains the upstream SDK's exact dependency versions. The local checkout determines which storage sources are compiled. Builds never pull or edit those repositories.

On a new Mac, choose a code signing identity with a private key in your login keychain. Run `security find-identity -p codesigning` and set `KEPLER_SIGN_IDENTITY` to its full 40-character certificate fingerprint for the first package. Subsequent builds reuse the public fingerprint in `~/Library/Application Support/Kepler/Signing/identity.sha1`. The private key stays in Keychain. Keep both across updates. A missing key, a conflicting override or an ad hoc identity stops packaging before the previous app is replaced.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
rustc --edition 2024 packaging/macos.rs -o target/package
target/package
codesign --verify --strict --verbose dist/Kepler-362c.app
# Quit the installed copy before updating it.
mkdir -p "$HOME/Applications"
ditto dist/Kepler-362c.app "$HOME/Applications/Kepler-362c.app"
codesign --verify --strict --verbose "$HOME/Applications/Kepler-362c.app"
open "$HOME/Applications/Kepler-362c.app"
```

For login registration, install the signed app in `~/Applications` and enable **Open at login** in Settings. The installed executable also supports `--enable-login`, `--disable-login` and `--login-status`. The app uses the system login item for the current user. It never silently re-enables a disabled item.

Use the installed copy for Screen. Switching from an ad hoc build to the local signing certificate may require a one-time grant. If the old entry still appears enabled and macOS prompts again, quit Kepler, remove the old entry under **Privacy & Security → Screen & System Audio Recording**, add `~/Applications/Kepler-362c.app`, enable it and reopen the app. Choosing a window for a preview is a separate action. The local certificate is for use on this Mac. The app is not notarized. Packaging expects the default Cargo target directory.

The offline tests use temporary databases and the real storage bridge. To check a configured account, run `dist/Kepler-362c.app/Contents/MacOS/kepler-362c --check`. The optional `--smoke-test` uses temporary databases, sends a synthetic question and a solid red test image to the remote service, and imports the public Rust README. It consumes remote inference capacity.

To test a code change through the real service, run `cargo test --locked live_code_change -- --ignored --nocapture`. It uses a synthetic project in a temporary folder and consumes remote inference capacity.

To test attachments through the real service, run `cargo test --locked live_attachment_interpretation -- --ignored --nocapture`. It uses three separate temporary chats and sends a synthetic text file, a two-color PNG and a WAV with three dog barks. It checks the answers and consumes remote inference capacity.

The optional tests `cargo test --locked live_project_question_and_next_step -- --ignored` and `cargo test --locked live_reasoning_levels -- --ignored` send synthetic examples to the configured remote service. They use the saved credentials and consume inference capacity.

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
| `/run` | Windows PowerShell 5.1, not zsh. Join commands with `;`, because `&&` is not available. **Stop** ends the whole process tree at once |
| `/code` | The same review and approval. Proposed commands run in PowerShell |
| Folders | Type a drive path, as in `/learn C:\Code\demo`, or use **Learn project** |
| Branches | Needs Git for Windows |
| Apps without confirmation | Packaged apps, Microsoft apps and programs under Program Files or System32. Others show their app ID first |
| Terminal | A new console window hosted by the default terminal. No automation permission is needed |
| Screen | There is no **Choose window**. **Select region** opens the Windows snipping overlay and takes the image it copies. It waits up to 45 seconds, because the overlay reports no cancellation. The image also stays on the clipboard and in the Snipping Tool history |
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
