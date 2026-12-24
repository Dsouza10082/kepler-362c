use anyhow::{Context, Result, bail, ensure};
use xt_model::credentials::Secret;

fn entry() -> Result<keyring::Entry> {
    Ok(keyring::Entry::new("ai.tacflow.kepler-362c", "Kepler")?)
}

pub fn save(key: &str) -> Result<()> {
    let key = key.trim();
    ensure!(
        !key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic()),
        "Invalid API key."
    );
    entry()?
        .set_password(key)
        .with_context(|| format!("Could not save the key in {}", crate::platform::KEY_STORE))
}

pub fn remove() -> Result<()> {
    match entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

pub fn read() -> Result<Secret> {
    let error = match entry()?.get_password() {
        Ok(key) => return Ok(Secret::new(key)),
        Err(e) => e,
    };
    let given = std::env::var("KEPLER_API_KEY").ok();
    match given.filter(|key| !key.trim().is_empty()) {
        Some(key) => Ok(Secret::new(key)),
        None if matches!(error, keyring::Error::NoEntry) => bail!("Add your API key in Settings."),
        None => Err(error.into()),
    }
}
