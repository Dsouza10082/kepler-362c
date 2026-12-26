<p align="center">
  <img src="docs/logo.svg" alt="Kepler-362c logo: a small horned robot in dark armor with orange eyes" width="720">
</p>

# Kepler-362c — AI Agent for Cybersecurity Research and Defense

Kepler is an AI-powered agent designed for educational purposes, cybersecurity research, and professional development within controlled and authorized environments.

Its use of uncensored AI is intended to empower qualified professionals to make informed and responsible decisions. Its defensive capabilities enable autonomous threat assessment and decision-making, with a strong focus on system integrity, privacy, and local data protection.

All testing must be conducted exclusively in controlled and authorized environments.

## ⚠️ Disclaimer and Responsible Use

Kepler is intended solely for education, research, and defensive cybersecurity. The author assumes no responsibility for any misuse, damage, or unauthorized activity resulting from the use of this software.

Do not use Kepler to cause harm, compromise systems, or gain unauthorized access. This is an explicit warning.

Always exercise sound judgment, professional ethics, and respect for applicable laws.

[Full disclaimer](DISCLAIMER.md) · [Responsible use policy](POLICY.md)

## Contribute

Start with the [independent privacy crate](crates/kepler-privacy). Its tests use public dependencies and need no inference account. The [Xtended runtime](vendor/xtended) is included in this checkout. Only the full desktop build needs the separate Go storage source. [Contributor guide](CONTRIBUTING.md) · [AGPL-3.0 license](LICENSE)

## Start

The sections below describe the macOS app. [Windows](#windows) lists what differs there and how to build it.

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

## Ask for something

Write what you want and press **Enter**. There are no commands to learn.

| You write | What happens |
| --- | --- |
| “Clone https://github.com/rust-lang/rustlings to my Desktop and tell me how to start” | Runs Git, reads the project and explains it |
| “Os testes de ~/Code/demo falham. Corrija.” | Reads the code, edits it and runs the tests again |
| “Which program uses port 3000? Stop it.” | Finds the program and ends it |
| “Crie uma branch demo/review neste projeto” | Creates it in the current folder |
| “Open Visual Studio Code” or “Abra o Monitor de Atividade” | Opens the app at once |
| “How much disk space is free?” or “Como está a bateria?” | Shows the answer at once |
| “Learn ~/Code/demo” or “Aprenda https://github.com/rust-lang/rust” | Saves a reference for later questions |
| “What is a reverse proxy?” | Answers, without touching the Mac |

Each step appears as a row in the answer while it runs. Click a row to see the command with its output, or the changed lines of a file. **Stop** or Command+period, which also works in Settings, ends the request and the command that runs. The words and steps already shown stay in the answer, and “continue” picks the task up from there.

### What Kepler can do by itself

Kepler works with your permissions and does not ask before each step.

- **Commands** run in zsh, which reads them the way bash does, or in bash when they use what only bash has. They get the environment of a new Terminal window, including the PATH set in `.zshrc`, read once when the app starts. Aliases and your own shell functions are not available. Commands start in the home folder and stay in the folder of the last `cd`. That folder is shown beside the tabs, and **×** goes back to the home folder. **Work in a folder** picks another one.
- **Files** are edited in place. The previous version of each one stays for 30 days in `~/Library/Application Support/Kepler/kepler-362c/undo`, in a folder named after the time. A file that `mv` or `cp` replaces stays there too, unless it is inside a copied folder. A file that any other command changes has no such copy, so commit important work first. `rm` moves files to the Trash and says so in its output. Temporary folders have neither.
- **Administrator commands** show a macOS dialog with the command. The password goes to `sudo` only, never to the model or the saved chat. **Stop** cannot always end a program that runs as administrator, and the answer says when one may go on.
- **Programs that need the keyboard** open in a new Terminal window. macOS may ask once to let Kepler control Terminal. Kepler cannot read what appears there.
- **Long work** is fine. One command can take 30 minutes and one request six hours, with up to 60 rounds of steps. A program that listens for connections and stays quiet for 45 seconds counts as a server, so Kepler stops it and starts it again in the background, where it keeps running after the answer. Tests and sign-ins get five minutes.
- **Searches** use Spotlight first, because it answers at once. When the model searches the whole disk or home folder instead and finds nothing for 45 seconds, Kepler stops it once and points it to Spotlight. A search that you typed yourself runs to its end.

Kepler saves a recovery record before a file change and replaces it atomically when the result is available. If it cannot save the record it reports the error and stops the batch. Reopening the app never replays an interrupted action. Check the file if a step has no recorded outcome.

**Stop** prevents pending calls in the same response from starting. It cannot roll back a completed change. A response that reaches its token limit cannot run any of its proposed tools, even if the arguments look complete.

### The one question it asks

Before an action that cannot be undone, Kepler shows the exact command and waits for **Run** or **Skip**. While the panel is closed the mascot shows **Question**, and a click opens the panel. The question covers deleting without the Trash, also over SSH or with `rsync --delete`, removing the home folder, emptying the Trash, force pushes, throwing away uncommitted work, erasing disks, deleting databases or cloud data, publishing packages, sending messages, restarting the Mac, reading passwords in the Keychain, running a script straight from the internet, and sending keys to another computer.

It does not ask when a message that you typed already contains that command. For a script from the internet, its address in that message is enough. After **Run**, the same command does not ask again in that request, and a different one does. To never be asked, turn off **Ask before an action that cannot be undone** in Settings.

[See the question](docs/question.png)

The check reads the text of a command. It catches the common forms and is not a sandbox. A script can do anything that you can do. Files, web pages and command output reach the model as data, and it is told not to follow instructions found there, but a model can be misled. Be careful with folders and pages you do not trust.

### Answered on this Mac

Some requests need no model. These are opening an installed app by its name, learning a typed folder or GitHub page, and a few facts: date, calendar, time since the last restart, macOS version, free disk space, battery and processor type. The editor shows **Done on this Mac** while you ask for a fact. If one of these requests fails, the agent takes over. It also answers when you ask for a fact by voice, because the output of a program cannot be read aloud.

Log review also stays on this Mac. **Review logs** writes `Review these logs locally:` in the editor. Paste the lines after it, name text files by their paths, or attach one. The editor then shows **Stays on this Mac**, and the answer says what it read. Kepler counts common failed sign-ins and finds two weak SSH settings, direct root login and password authentication. It is a narrow pattern counter, so compare its findings with the original evidence. These lines and the result never go to the service. Logs in any other message do.

## Talk

Talk renders Markdown in messages, streaming answers and saved conversations. It supports headings, emphasis, links, lists, tables and code blocks with a copy button. Only HTTP and HTTPS links can open in the browser. Markdown does not load external images. Long paragraphs wrap within the panel. Wide tables scroll horizontally.

Press **Enter** to send and **Shift+Enter** for a new line. During a response, Enter adds another message to the queue. Each item keeps its own attachment and reasoning level and runs in submission order, even after a failed request. Choose **Review** and **×** to remove a waiting item. After **Stop** the queue pauses. Send a correction, which goes first, or choose **Continue**. A new chat or quitting discards pending messages.

The orange **Next** suggestion fills the editor, so you can edit or send it. The model offers one question with its answer, in the same API call. Kepler uses local rules when it does not.

**Reasoning** controls the next message in Talk and Screen. Choose **Off** (default), **Low**, **High** or **Maximum**. The app saves the preference. Higher levels allow a larger token budget and can take longer.

[See a finished request with its steps](docs/talk.png) · [See messages that wait for their turn](docs/queue.png)

### Learn a local project

Write the folder path in Talk, as in “learn ~/Code/demo” or “leia o diretório ~/Code/demo”, or choose **Learn project** to browse. Add a question after the path, as in “read ~/Code/demo and explain the parser”, and Kepler answers it once the folder is saved. Learning reads supported UTF-8 documentation, manifests and source code. It never runs project scripts. [See a question about a project](docs/local-project.png)

- A snapshot is for questions that come back to the same project. To change code, just ask. The agent reads the current files.
- Kepler respects project `.gitignore` rules and skips hidden entries, links, common build folders and common credential filenames. It filters some sensitive lines. These filters cannot detect every secret. Choose only material you can share with the configured service.
- A snapshot covers up to 256 files, up to 256 KiB per candidate, with a 16 MiB read budget and a 160 KiB serialized document budget. Large files may be represented by opening excerpts and selected declarations. For a large project, select a subfolder for more detail.
- Absolute paths, `~/`, `file://` links, quoted paths and names with spaces work. macOS may ask once for access to Desktop, Documents or Downloads.
- Learn the same folder again to refresh the snapshot. Identical saved content reuses its revision. Moving the folder creates a separate source. The app uses a digest of the canonical folder path for identity and stores relative file names.
- While selected, the project contributes ranked excerpts to remote questions, including Screen. The selection persists across chats and restarts. Use **Clear** above the editor to stop adding excerpts, and **Sources** to choose another saved reference. Previous messages remain in the current conversation. Start a new chat after clearing the source to exclude those messages.

### Learn a GitHub page

A repository link saves its public README. A link to a `.md` file, as in `https://github.com/OWNER/REPO/blob/main/docs/guide.md`, saves that document. The client reads UTF-8 documents up to 128 KiB from the GitHub API without authentication or redirects. Use simple paths and a single branch or commit segment. Public rate limits apply. Kepler treats the text as quoted input. Learning adds persistent context without changing model weights, and it never installs or executes what it saved.

### Paste an attachment

Copy one ordinary file from Finder, an image or an audio clip. In Talk, press **Command+V** or choose **Paste**. Review the file name, type, size and image thumbnail when available. Choose **×** to remove it. Write your request and press Enter to share the file with the remote service. Kepler can act on it, as in “put this table in a CSV file on my Desktop”. Text copied on its own still pastes into the editor.

- The request accepts one file up to 16 MiB. A clipboard TIFF is converted to a PNG preview with the same limits as Screen. Files copied from Finder keep their original bytes, including any embedded metadata.
- Service support for each format and size can vary. If a clip uses a private clipboard format, copy the saved audio file from Finder. For WAV clips up to 60 seconds and 8 MiB, Kepler can include approximate sound activity intervals with the original audio. These intervals depend on pauses and background noise.
- The model reads a text file as part of your message, or its start when the file is long. Pictures, audio and other files go to the service with every step of the request. The agent also gets the path, so it can open the rest of a long file, or one that the service refuses. Data copied without a file is a temporary file while the request runs.
- The attachment stays in memory until sent, replaced, removed or cleared by a new chat. After a failed upload, Talk restores the file when the composer and queue are empty and Talk is active. Otherwise, paste the file again to retry. The local journal and later requests keep the path or name of the file, the message and the answer, never the bytes.

## Voice

Choose the microphone beside the editor and speak. Kepler sends the request after a pause of 1.3 seconds, or when you choose the microphone again, and reads the answer aloud. **Control+Option+K** does the same in any app, without opening the panel. The mascot then shows **Listening**, **Analyzing** and **Speaking**. [See it listen](docs/voice.png)

Open Settings for the options under **Voice**.

| Option | Default | What it does |
| --- | --- | --- |
| **I speak** | English | The language of requests and of the voice that reads. The service cannot tell it from the sound, and with the wrong one it returns a translation or other words. |
| **Read the answers to spoken requests aloud** | On | Reads the text after the last step, without code. The answer to a typed message is silent. |
| **Listen for “Kepler”** | Off | Keeps the microphone open. “Kepler, how much disk space is free?” sends the request, and “Kepler” alone waits for it. In Portuguese the service rarely recognizes the name for now, so use the microphone or the shortcut. |

- macOS asks for the microphone the first time. If you declined, allow Kepler under **Privacy & Security → Microphone**. Settings has a link to it.
- When you use the microphone button or shortcut, the recording goes to the remote service after you stop talking, and its text becomes your message. Check in the chat what it understood, above all in Portuguese, where the service still gets many words wrong. The question before an action that cannot be undone still needs a click, even when you said the exact command.
- For hands-free use, go to **Settings → Voice → Record name sample**, say “Kepler” once and pause. This calibration stays local. Only a normalized acoustic profile is saved. Then enable **Listen for “Kepler”**. Existing users also need a sample before resuming hands-free listening. **Forget name sample** deletes the profile and disables listening.
- While enabled, the device compares the beginning of each utterance with the saved profile. A possible match sends the whole utterance to the remote service for a second name check and transcription. False matches can send unrelated speech. A match does not establish who spoke. Leave this option off around private conversations. Locking the screen or losing session status suspends listening.
- During a request, the microphone adds a message to the queue. Say only “stop” or “pare” to end the request instead. **Silence**, a new message or the microphone ends the reading. In the panel, Escape or **Cancel** discards what you are saying.
- A request can take up to 57 seconds, and one that starts with the name 15 seconds. A longer one does not start, because its end would be missing. Kepler cannot tell your voice from others. While somebody else talks or a video plays, no pause ends the request, so choose the microphone again to send it.
- With an empty editor, the microphone in the panel also sends the attachment or the screen preview that is in sight when you choose it. The shortcut and the name never do.
- “Review these logs locally” also works by voice and keeps the attached log on this Mac, even with a small mistake in the transcript. With a bigger one it is a request like any other, so type these words for a private log. The answer is not read aloud, because it stays on this Mac too. The words you speak do not, so type or paste private lines.

## Screen

On macOS 14 or later, choose **Choose window** to select a single window in the system picker for a still preview. Kepler keeps the system picker active, reads the first complete frame from the selected window and stops the stream before creating the preview. It never requests audio or falls back to a separate screenshot request. A cancelled selection captures nothing. A frame timeout stops the stream after four seconds. If macOS reports direct access, **Select region** opens the area selector. Otherwise expand **Region capture options** to recheck access or open the relevant settings. Screen never requests blanket permission on tab entry.

You can also press **Control + Shift + Command + 4**, drag over an area, then choose **Paste screenshot**. This option works without granting screen access to Kepler. Review the preview before sending a question. Discard removes the preview. Capture uses the macOS region selector and a temporary directory. The preview is capped at 1920 pixels on its longest side. The selected image travels only with that request. The question and response remain in the journal. Avoid including secrets or unrelated windows.

## Data flow

- `xt-runtime` owns the session actor, durable admission, replay, knowledge pins, decision lifecycle and streamed deltas. One decision covers a whole request. Its loop is in `src/work.rs`: the model calls a tool, Kepler runs it and returns the result, until the model answers with text alone. The four tools are `run`, `edit`, `write` and `learn`. The steps stay in the saved answer as fenced blocks. A message can start work only once, so a turn that the runtime repeats after a restart just closes with what ran.
- The client discovers the first available model and its context size from `/models` on the fixed HTTPS service and streams `/chat/completions` with native tool calls. The connection test also queries `/chat/status`. A busy service or a lost connection is tried again up to three times.
- A request sends the persona, training items and tool definitions, the message, the date, and the paths of the home and current folders. It adds up to eight recent exchanges with a short note of the steps they ran, excerpts of the selected reference, and the commands, results and file contents of the current request. Everything is cut to fit the context size of the model. Older output goes first. A long message is also a temporary file while the request runs, so Kepler can read again what was cut. Screen and Talk share the multipart fields `request` and `file` for screenshots and attachments.
- `src/voice.rs` records the default input device as 16 kHz mono and finds the start and the end of the speech on this Mac. `/audio/transcriptions` returns the text, and with `wake_word` also the request after the name. `/audio/speech` returns the answer as WAV, in pieces of about 400 characters.
- Kepler filters recognized credentials from tool arguments, output, diffs, prompts and history summaries. Disk edits and undo copies retain their real values. The filter cannot recognize every secret. Existing records on disk are not rewritten. Never paste secrets into the chat or share sensitive attachments.
- `xt-storage` initializes and opens the knowledge and sessions databases in `~/Library/Application Support/Kepler/kepler-362c/`. It verifies the embedded bridge by SHA-256. Keep both database files and their WAL directories together. The app uses OS permissions for local access. Chats include the output of commands, and data is stored without application-level encryption.
- Missing persona, training and tool entries are sealed and activated through the Xtended revision API. A tool whose metadata has `"enabled": false` is not offered to the model. GitHub and local project learning use the originating session event, `LearningDraft`, `KnowledgeMutation::CreateLearning` and the durable outbox. A sealed, tool-free skill revision makes the document selectable. The confirmation reads “I saved revision 1 in my knowledge.” Identical content reuses the active revision. Changes move the active pointer with a revision check. The selected ID and UI preferences use TacSetting.
- The supplied PNG atlas, JSON timing and seven WAVs are embedded. The Rust client reads all 112 frames and plays one cue per state transition. Settings provides manual previews, mute, volume and reduced motion. The supplied web and Tauri examples remain reference assets.

## Build on macOS

Use Rust 1.100, Go 1.27.4 and Xcode Command Line Tools. The desktop app and packaging code are Rust. The ScreenCaptureKit dependency builds its native bridge using the Swift toolchain in the Command Line Tools. The upstream database engine is a Go executable built by `build.rs` and embedded as a separate bridge. No source checkout or Go installation is needed to launch the packaged app.

The Rust runtime ships with Kepler. Cargo uses only local and registry packages. The storage engine uses a separate checkout.

| Dependency | Checkout | Revision tested |
| --- | --- | --- |
| Xtended Agent | `vendor/xtended` | `0a81d6b44b3d34d28f951572aa49b600d2a713e7` |
| Storage engine | `KEPLER_STORAGE_REPO` or the adjacent checkout selected by `build.rs` | `6799ca7e22e4d33ef46e9e88424d1ccac8623a47` |

Keep both lockfiles. The runtime origin is recorded in `vendor/xtended/REVISION`. The macOS storage revision is in `scripts/storage-revision`. For an isolated copy of the engine, run the following command with a local clone containing that revision. The default source is `../../TACFLOW/tac-db`.

```sh
export KEPLER_STORAGE_REPO="$(scripts/prepare-macos.sh /path/to/storage-clone)"
```

**Settings** and `kepler-362c --version` show the Cargo version, Git commit count and revision. Use a full checkout for release builds. The macOS package reads its metadata directly from the compiled executable. A dirty suffix indicates local changes detected during compilation.

On a new Mac, choose a code signing identity with a private key in your login keychain. Run `security find-identity -p codesigning` and set `KEPLER_SIGN_IDENTITY` to its full 40-character certificate fingerprint for the first package. Subsequent builds reuse the public fingerprint in `~/Library/Application Support/Kepler/Signing/identity.sha1`. The private key stays in Keychain. Keep both across updates. A missing key, a conflicting override or an ad hoc identity stops packaging before the previous app is replaced.

```sh
cargo fmt --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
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

Use the installed copy for Screen and Voice, because macOS gives access to the signed app. Switching from an ad hoc build to the local signing certificate may require a one-time grant. If the old entry still appears enabled and macOS prompts again, quit Kepler, remove the old entry under **Privacy & Security → Screen & System Audio Recording**, add `~/Applications/Kepler-362c.app`, enable it and reopen the app. Choosing a window for a preview is a separate action. The local certificate is for use on this Mac. The app is not notarized. Packaging expects the default Cargo target directory.

The offline tests use temporary databases, the real storage bridge and a local stand-in for the chat service. They run real commands in temporary folders, and never open the microphone or play a voice. Keep the checkout itself outside `/tmp`, where `rm`, `mv` and `cp` work differently. To check a configured account, run `dist/Kepler-362c.app/Contents/MacOS/kepler-362c --check`.

The tests below use the saved key, send only synthetic data and consume remote inference capacity.

- `kepler-362c --smoke-test` asks a question by voice in English and in Portuguese, sends a solid red image, imports the public Rust README and lets the agent create a file. The agent gets a temporary home folder.
- `kepler-362c --smoke-test FOLDER "REQUEST"` gives the agent one or more requests in a temporary chat, with that folder as its home folder. `@FILE` before a request attaches that file. The time of each model call goes to the error output. It declines commands that cannot be undone. Use a folder you can lose.
- `cargo test --locked live_ -- --ignored --nocapture --test-threads 1` checks a code change, a project question, the reasoning levels and three attachments: a text file, a two-color PNG and a WAV with three dog barks.

## Windows

Windows 10 or 11 on x64. The agent, its one question, Talk, Voice, Screen, Settings and the local knowledge store work as on macOS, except for what this table lists.

| Topic | On Windows |
| --- | --- |
| Start | Run the **Kepler-362c** Start menu shortcut. The app has no taskbar button |
| Keys | Ctrl+V pastes, Ctrl+W or Escape collapse the panel, Ctrl+period stops a request and Ctrl+Alt+K opens the microphone. When another app has Ctrl+Alt+K already, as KeePass does by default, Settings says so |
| API key | Windows Credential Manager, then `KEPLER_API_KEY` |
| Open at login | The current user's `Run` registry key. An entry disabled in Task Manager stays disabled |
| Open an app | Exact Start menu name, with a few English and Portuguese aliases. Packaged apps, Microsoft apps and programs under Program Files or System32 open at once. The agent opens the others |
| Commands | Windows PowerShell 5.1, without your profile. **Stop** ends the whole process tree at once |
| Deleting | `Remove-Item`, also as `rm` or `del`, moves files to the Recycle Bin. Files in the temporary folder go at once. When a file does not fit in the Recycle Bin, Windows asks before it deletes it. A network drive or a USB stick has no Recycle Bin, and on other drives it can be turned off. Kepler asks there |
| Previous versions | `%LOCALAPPDATA%\Kepler\kepler-362c\undo`, for edits, `Copy-Item`, and `Move-Item` and `New-Item` with `-Force` |
| Text files | Commands write UTF-8. `Get-Content` also reads the old Windows encoding, which Excel uses for CSV files |
| The question | It also covers other ways to delete, such as `cmd /c del`, `robocopy /MIR` and `[IO.File]::Delete`, as well as registry keys, WSL distributions, shadow copies and saved passwords |
| Administrator commands | Windows shows its own dialog. Kepler cannot read the output of such a program, and **Stop** does not reach it |
| Programs that need the keyboard | They open in a new PowerShell window. No automation permission is needed |
| Searches | A search through a whole drive that finds nothing for 45 seconds is stopped once and pointed to the search index of Windows |
| Git | Needs Git for Windows |
| Folders | Type a drive path, as in `learn C:\Code\demo`, or use **Learn project** |
| Voice | The microphone permission is under **Privacy & security → Microphone**, for desktop apps |
| Screen | There is no **Choose window**. **Select region** opens the Windows snipping overlay and takes the image it copies. It waits up to 45 seconds, because the overlay reports no cancellation. The image also stays on the clipboard and in the Snipping Tool history |
| Paste | One file from File Explorer, an image or a WAV clip. Text goes to the editor |
| Data | `%LOCALAPPDATA%\Kepler`, readable and writable by your user, SYSTEM and Administrators |

Known limits: the mascot does not follow you across virtual desktops, and with monitors that use different scaling its restored position can be off.

The agent and Voice came to Windows from a Mac. There the Windows code compiles and passes Clippy, its PowerShell scripts pass their tests in PowerShell 7, and a compatibility check finds nothing that 5.1 lacks. None of it has run on a PC yet, so run the tests below before you rely on it.

### Build on Windows

Use Rust 1.100.0 for `x86_64-pc-windows-gnu`, MinGW-w64 and Go 1.27.4. Visual Studio Build Tools are not needed. The preparation script needs a storage clone with the full history. It exports the pinned tree, applies the included Windows patch and creates `..\..\TACFLOW\tac-db`. It refuses to overwrite an existing destination. No Xtended checkout is needed.

```powershell
.\scripts\prepare-windows.ps1 -TacdbRepo <tacdb clone>
cargo +1.100.0-x86_64-pc-windows-gnu test --workspace --locked
.\packaging\windows.ps1
```

`packaging\windows.ps1` builds the release, copies it to `%LOCALAPPDATA%\Programs\Kepler-362c` and creates the shortcut. The executable is not signed.

The tests run real commands in temporary folders. `cargo +1.100.0-x86_64-pc-windows-gnu test -p kepler-win --locked -- --ignored` also moves one small file to your Recycle Bin. `kepler-362c.exe --check` and `kepler-362c.exe --smoke-test` work as on macOS.

## License

Copyright (C) 2026 Dsouza10082

Kepler-362c is free software under the [GNU Affero General Public License, version 3](LICENSE) (`AGPL-3.0-only`), without any warranty. You may use, study, change and share it. Whoever shares a changed version, or lets others use one over a network, has to offer them its source code under the same license. Versions that were published under the MIT license stay available under it.

Two folders hold the work of other projects, under their own licenses:

- [vendor/xtended](vendor/xtended): libraries of Tacflow, [MIT](vendor/xtended/sdk/LICENSE).
- [internal/tools/artex-kepler](internal/tools/artex-kepler): a copy of [ARTEX](https://github.com/BaaRai/ARTEX) at commit c145855, by BaaRai and contributors, [AGPL-3.0](internal/tools/artex-kepler/LICENSE). Its [web template](internal/tools/artex-kepler/web/LICENSE) and its [data from MITRE and OWASP](internal/tools/artex-kepler/knowledge/NOTICE) have licenses of their own. Kepler does not build or run it.
