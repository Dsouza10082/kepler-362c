//! Package the release executable and the supplied 256px icon for local macOS use.
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
};

const APP: &str = "Kepler-362c.app";
const BUNDLE_ID: &str = "ai.tacflow.kepler-362c";

fn fingerprint(value: &str) -> io::Result<String> {
    let value = value.trim();
    if value.len() != 40 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other(
            "Expected a complete code signing certificate SHA-1 fingerprint. Ad hoc signing is disabled.",
        ));
    }
    Ok(value.to_ascii_uppercase())
}

fn identity(pin: &Path, requested: Option<&str>) -> io::Result<String> {
    let requested = requested.map(fingerprint).transpose()?;
    match fs::read_to_string(pin) {
        Ok(value) => {
            let saved = fingerprint(&value)?;
            if requested.is_some_and(|id| id != saved) {
                return Err(io::Error::other("KEPLER_SIGN_IDENTITY conflicts with the saved Kepler signing certificate"));
            }
            Ok(saved)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => requested.ok_or_else(|| {
            io::Error::other("First build requires KEPLER_SIGN_IDENTITY. Use the certificate fingerprint from security find-identity -p codesigning.")
        }),
        Err(e) => Err(e),
    }
}

fn package(app: &Path, signer: &str) -> io::Result<()> {
    let contents = app.join("Contents");
    fs::create_dir_all(contents.join("MacOS"))?;
    fs::create_dir_all(contents.join("Resources"))?;
    fs::copy(
        "target/release/kepler-362c",
        contents.join("MacOS/kepler-362c"),
    )?;
    // Use the revision embedded in this exact executable, even after a branch switch.
    let metadata = Command::new(contents.join("MacOS/kepler-362c"))
        .arg("--bundle-info")
        .output()?;
    if !metadata.status.success() || !metadata.stdout.starts_with(b"<?xml") {
        return Err(io::Error::other(
            "Missing bundle metadata. Rebuild the release executable.",
        ));
    }
    fs::write(contents.join("Info.plist"), metadata.stdout)?;
    let png = include_bytes!("../assets/animation/src-tauri/icons/icon.png");
    let mut icon = fs::File::create(contents.join("Resources/Kepler.icns"))?;
    icon.write_all(b"icns")?;
    icon.write_all(&(png.len() as u32 + 16).to_be_bytes())?;
    icon.write_all(b"ic08")?;
    icon.write_all(&(png.len() as u32 + 8).to_be_bytes())?;
    icon.write_all(png)?;
    drop(icon);
    let signed = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", signer])
        .arg(app)
        .status()?;
    if !signed.success() {
        return Err(io::Error::other(
            "Signing failed. Check the saved certificate and its private key in Keychain.",
        ));
    }
    let requirement = format!(r#"identifier "{BUNDLE_ID}" and certificate leaf = H"{signer}""#);
    let verified = Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict", &format!("-R={requirement}")])
        .arg(app)
        .status()?;
    if !verified.success() {
        return Err(io::Error::other(
            "The package does not match the Kepler signing identity",
        ));
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let pin = PathBuf::from(env::var_os("HOME").ok_or_else(|| io::Error::other("Missing HOME"))?)
        .join("Library/Application Support/Kepler/Signing/identity.sha1");
    let requested = env::var("KEPLER_SIGN_IDENTITY").ok();
    let signer = identity(&pin, requested.as_deref())?;
    let dist = Path::new("dist");
    fs::create_dir_all(dist)?;
    let app = dist.join(APP);
    let stage = dist.join(format!(".package-{}", std::process::id()));
    fs::create_dir(&stage)?;
    let candidate = stage.join(APP);
    let previous = stage.join("previous.app");
    let result = (|| -> io::Result<()> {
        package(&candidate, &signer)?;
        // Store only the public fingerprint. Never silently replace a saved pin.
        fs::create_dir_all(pin.parent().unwrap())?;
        if !pin.try_exists()? {
            writeln!(fs::File::create_new(&pin)?, "{signer}")?;
        }
        identity(&pin, Some(&signer))?;
        if app.try_exists()? {
            fs::rename(&app, &previous)?;
        }
        if let Err(e) = fs::rename(&candidate, &app) {
            if previous.try_exists()? {
                fs::rename(&previous, &app)?;
            }
            return Err(e);
        }
        Ok(())
    })();
    if result.is_ok() || !previous.try_exists()? {
        fs::remove_dir_all(&stage)?;
    }
    result?;
    println!("{}", app.display());
    Ok(())
}
