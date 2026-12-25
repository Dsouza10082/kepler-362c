#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod agent;
mod applications;
mod attachment;
mod checkpoint;
mod companion;
mod credentials;
mod desktop;
#[cfg(test)]
mod fake;
mod files;
mod folder;
mod github;
mod inference;
mod local;
mod login;
mod markdown;
mod mascot;
mod memory;
mod platform;
use kepler_privacy as privacy;
mod project;
mod screen;
mod shell;
mod steps;
mod suggestion;
mod ui;
mod utilities;
mod voice;
mod work;
mod worker;

use anyhow::{Context, Result, bail, ensure};
use std::{
    path::Path,
    process::Command,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use worker::Language;

const VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " · build ",
    env!("KEPLER_BUILD"),
    " · ",
    env!("KEPLER_REVISION")
);

#[cfg(target_os = "macos")]
fn bundle_info() -> String {
    include_str!("../packaging/Info.plist")
        .replace("@VERSION@", env!("CARGO_PKG_VERSION"))
        .replace("@BUILD@", env!("KEPLER_BUILD"))
        .replace("@REVISION@", env!("KEPLER_REVISION"))
}

fn main() -> Result<()> {
    if let Some(arg) = std::env::args().nth(1) {
        #[cfg(windows)]
        kepler_win::attach_parent_console();
        match arg.as_str() {
            "--version" => println!("Kepler-362c {VERSION}"),
            #[cfg(target_os = "macos")]
            "--bundle-info" => print!("{}", bundle_info()),
            "--login-status" => println!("{}", login::status()),
            "--enable-login" => println!("{}", login::configure(true)?),
            "--disable-login" => println!("{}", login::configure(false)?),
            "--save-key" => {
                use std::io::IsTerminal;
                ensure!(
                    !std::io::stdin().is_terminal(),
                    "Pipe the key through standard input or use Settings."
                );
                let mut key = String::new();
                std::io::stdin().read_line(&mut key)?;
                credentials::save(&key)?;
                println!("Saved to {}.", platform::KEY_STORE);
            }
            "--check" => println!(
                "{}",
                tokio::runtime::Runtime::new()?.block_on(inference::Service::remote().status())?
            ),
            "--smoke-test" => smoke_test(std::env::args().skip(2).collect())?,
            // A command of the agent sends the files that it deletes here, as a list.
            #[cfg(windows)]
            "--recycle" => {
                let list = std::env::args_os().nth(2).context("No list of files.")?;
                let list = std::fs::read_to_string(list)?;
                kepler_win::recycle(&list.lines().map(Into::into).collect::<Vec<_>>())?;
            }
            _ => bail!(
                "Options: --version, --check, --save-key, --smoke-test, --login-status, --enable-login, --disable-login"
            ),
        }
        return Ok(());
    }
    let root = dirs::data_local_dir()
        .context("No application data directory.")?
        .join("Kepler");
    let icon = eframe::icon_data::from_png_bytes(include_bytes!(
        "../assets/animation/src-tauri/icons/icon.png"
    ))
    .unwrap();
    let options = eframe::NativeOptions {
        viewport: companion::viewport().with_icon(icon),
        ..Default::default()
    };
    eframe::run_native(
        "Kepler-362c",
        options,
        Box::new(move |cc| Ok(Box::new(ui::Desktop::new(&cc.egui_ctx, root)))),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

/// Requests to the real service in a temporary chat. The agent works in another process with a
/// home folder of its own, so a wrong step cannot reach the user's files through `~`.
fn smoke_test(args: Vec<String>) -> Result<()> {
    const INSIDE: &str = "KEPLER_SMOKE_TEST";
    if std::env::var_os(INSIDE).is_some() {
        return tokio::runtime::Runtime::new()?.block_on(smoke(args));
    }
    let empty = tempfile::tempdir()?;
    let home = args.first().map_or(empty.path(), Path::new);
    let home = platform::canonical(home).context("The folder for the test does not exist.")?;
    // macOS finds the Keychain through the home folder, so the key goes along.
    let status = Command::new(std::env::current_exe()?)
        .arg("--smoke-test")
        .args(&args)
        .env(platform::HOME, home)
        .env("KEPLER_API_KEY", credentials::read()?.expose())
        .env(INSIDE, "1")
        .status()?;
    ensure!(status.success(), "The smoke test failed.");
    Ok(())
}

async fn smoke(args: Vec<String>) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let control = work::Control::default();
    let agent = agent::Agent::start(tmp.path(), control.clone()).await?;
    let send = async |text: &str, file| {
        // Nobody can answer here, so a command that cannot be undone does not run.
        let decline = async {
            loop {
                if let Some(question) = control.question.lock().unwrap().take() {
                    println!("Declined: {}", question.command);
                    let _ = question.reply.send(false);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        let start = Instant::now();
        let answer = tokio::select! {
            answer = agent.send(text.into(), file, Default::default(), |_| {}) => answer?,
            () = decline => unreachable!(),
        };
        let time = start.elapsed().as_secs_f32();
        println!("> {text}\n{answer}\n({time:.0}s)\n");
        anyhow::Ok(answer)
    };
    if !args.is_empty() {
        let mut file = None;
        for request in &args[1..] {
            match request.strip_prefix('@') {
                Some(path) => file = Some(attachment::Source::File(path.into()).load()?.file),
                None => drop(send(request, file.take()).await?),
            }
        }
        return agent.close().await;
    }
    // The voice of the service asks, the service writes it down, and the agent answers.
    let service = inference::Service::remote();
    control.spoken.store(true, Ordering::Relaxed);
    for (language, question) in [
        (Language::English, "What is the capital of Portugal?"),
        (Language::Portuguese, "Qual é a capital de Portugal?"),
    ] {
        let sound = service.speech(question, language.code()).await?;
        let heard = service.transcribe(&sound, language.code(), None).await?;
        let answer = send(&heard.text, None).await?;
        // In Portuguese the service still gets words wrong.
        ensure!(
            language == Language::Portuguese || answer.contains("Lisbon"),
            "Unexpected answer: {answer}"
        );
    }
    control.spoken.store(false, Ordering::Relaxed);
    let fixture = image::RgbImage::from_pixel(256, 256, image::Rgb([230, 20, 20]));
    let mut buffer = std::io::Cursor::new(Vec::new());
    fixture.write_to(&mut buffer, image::ImageFormat::Png)?;
    let screen = attachment::Attachment::screen(buffer.into_inner());
    let color = "What color is the image? Answer with one word.";
    send(color, Some(screen)).await?;
    send("Learn https://github.com/rust-lang/rust", None).await?;
    // The agent has to use its tools here, because the answer is only on this Mac.
    let task = "Create the file numbers.txt here with the numbers 1 to 5, one on each line.";
    send(task, None).await?;
    let home = crate::platform::home().context("No home folder.")?;
    let text = std::fs::read_to_string(home.join("numbers.txt"))?;
    // PowerShell ends its lines with \r\n and writes a mark before UTF-8.
    let text = text.trim_start_matches('\u{feff}').replace('\r', "");
    ensure!(text.trim() == "1\n2\n3\n4\n5", "Unexpected file: {text}");
    agent.close().await
}
