//! Package the release executable and the supplied 256px icon for local macOS use.
use std::{
    fs,
    io::{self, Write},
    path::Path,
    process::Command,
};

fn main() -> io::Result<()> {
    let app = Path::new("dist/Kepler-362c.app");
    let contents = app.join("Contents");
    fs::create_dir_all(contents.join("MacOS"))?;
    fs::create_dir_all(contents.join("Resources"))?;
    fs::copy(
        "target/release/kepler-362c",
        contents.join("MacOS/kepler-362c"),
    )?;
    fs::write(contents.join("Info.plist"), include_str!("Info.plist"))?;
    let png = include_bytes!("../assets/animation/src-tauri/icons/icon.png");
    let mut icon = fs::File::create(contents.join("Resources/Kepler.icns"))?;
    icon.write_all(b"icns")?;
    icon.write_all(&(png.len() as u32 + 16).to_be_bytes())?;
    icon.write_all(b"ic08")?;
    icon.write_all(&(png.len() as u32 + 8).to_be_bytes())?;
    icon.write_all(png)?;
    drop(icon);
    let identity = std::env::var_os("KEPLER_SIGN_IDENTITY").unwrap_or_else(|| "-".into());
    let status = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign"])
        .arg(identity)
        .arg(app)
        .status()?;
    if !status.success() {
        return Err(io::Error::other("Local code signing failed"));
    }
    println!("{}", app.display());
    Ok(())
}
