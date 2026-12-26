//! A single private checkpoint for the active turn. Recovery never replays tools.
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;
use std::{fs, io::Write, path::Path};
use xt_domain::ids::TurnId;

const RECORD: &str = "work.json";

#[derive(Serialize)]
struct Record<'a> {
    turn: String,
    text: &'a str,
    done: bool,
}

pub fn save(data: &Path, turn: TurnId, text: &str, done: bool) -> Result<()> {
    replace(data, |file| {
        serde_json::to_writer(
            file,
            &Record {
                turn: turn.to_string(),
                text,
                done,
            },
        )?;
        Ok(())
    })
    .context("Could not save the recovery record. Check free space and folder permissions.")
}

fn replace(data: &Path, write: impl FnOnce(&mut fs::File) -> Result<()>) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(data)?;
    write(tmp.as_file_mut())?;
    tmp.flush()?;
    tmp.as_file().sync_all()?;
    tmp.persist(data.join(RECORD))?;
    #[cfg(unix)]
    fs::File::open(data)?.sync_all()?;
    Ok(())
}

#[test]
fn interrupted_save_keeps_last_record() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let turn = TurnId::generate(&xt_domain::ids::SystemIds);
    save(dir.path(), turn, "first", true)?;
    let result = replace(dir.path(), |f| {
        f.write_all(b"{")?;
        anyhow::bail!("simulated short write")
    });
    assert!(result.is_err());
    assert_eq!(recover(dir.path(), turn), "first");
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(dir.path().join(RECORD))?.permissions().mode() & 0o077,
            0
        );
    }
    save(dir.path(), turn, "second", false)?;
    assert!(recover(dir.path(), turn).starts_with("second"));
    assert!(!recover(dir.path(), TurnId::generate(&xt_domain::ids::SystemIds)).contains("second"));
    Ok(())
}

/// The steps of a request that Kepler was closed in the middle of. They never run again.
pub fn recover(data: &Path, turn: TurnId) -> String {
    const CLOSED: &str =
        "Kepler was closed before this was finished. Ask me to continue if you still need it.";
    let record: Value = fs::read(data.join(RECORD))
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_default();
    let text = crate::privacy::redact(record["text"].as_str().unwrap_or_default());
    let text = text.trim_end();
    if record["turn"] != turn.to_string() || text.is_empty() {
        CLOSED.into()
    } else if record["done"] == true {
        text.into()
    } else {
        format!("{text}\n\n{CLOSED}")
    }
}
