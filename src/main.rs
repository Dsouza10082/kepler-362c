#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod agent;
mod applications;
mod attachment;
mod branch;
mod coding;
mod companion;
mod credentials;
mod desktop;
mod folder;
mod github;
mod inference;
mod local;
mod login;
mod markdown;
mod mascot;
mod memory;
mod platform;
mod project;
mod screen;
mod shell;
mod suggestion;
mod ui;
mod utilities;
mod worker;

use anyhow::{Context, Result, bail};

fn main() -> Result<()> {
    if let Some(arg) = std::env::args().nth(1) {
        #[cfg(windows)]
        kepler_win::attach_parent_console();
        match arg.as_str() {
            "--login-status" => println!("{}", login::status()),
            "--enable-login" => println!("{}", login::configure(true)?),
            "--disable-login" => println!("{}", login::configure(false)?),
            "--save-key" => {
                use std::io::IsTerminal;
                anyhow::ensure!(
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
                tokio::runtime::Runtime::new()?.block_on(inference::status())?
            ),
            "--smoke-test" => tokio::runtime::Runtime::new()?.block_on(smoke())?,
            _ => bail!(
                "Options: --check, --save-key, --smoke-test, --login-status, --enable-login, --disable-login"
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

async fn smoke() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let a = agent::Agent::start(tmp.path()).await?;
    let answer = a
        .send("Reply with only the word Ready.".into(), None, |_| {})
        .await?;
    println!("Chat: {answer}");
    let fixture = image::RgbImage::from_pixel(256, 256, image::Rgb([230, 20, 20]));
    let mut buffer = std::io::Cursor::new(Vec::new());
    fixture.write_to(&mut buffer, image::ImageFormat::Png)?;
    let color = a
        .send(
            "What color is the image? Answer with one word.".into(),
            Some(attachment::Attachment::screen(buffer.into_inner())),
            |_| {},
        )
        .await;
    println!("Screen: {}", color?);
    let result = a
        .send(
            "/learn https://github.com/rust-lang/rust".into(),
            None,
            |_| {},
        )
        .await?;
    println!("{result}");
    println!("{}", a.send("/sources".into(), None, |_| {}).await?);
    a.close().await
}
