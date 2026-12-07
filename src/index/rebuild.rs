//! Operator-requested cache resets. The generation survives an unreadable database.
use super::{IndexConfig, sidecar};
use std::io::{Read, Write};

pub(super) fn applied_generation(config: &IndexConfig) -> Result<u64, String> {
    let file = match std::fs::File::open(sidecar(config, ".generation")) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(_) => return Err("cannot read index rebuild generation".into()),
    };
    let mut bytes = Vec::new();
    file.take(33)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read index rebuild generation")?;
    if bytes.len() > 32 {
        return Err("invalid index rebuild generation file".into());
    }
    std::str::from_utf8(&bytes)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .ok_or_else(|| "invalid index rebuild generation file".into())
}

/// Called only after schema initialization succeeds, before any worker starts.
/// A failed/interrupted initialization leaves the request pending for next startup.
pub(super) fn record_generation(config: &IndexConfig) -> Result<(), String> {
    let parent = config
        .database_file
        .parent()
        .ok_or("invalid index database path")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)
        .map_err(|_| "cannot persist index rebuild generation")?;
    writeln!(file, "{}", config.rebuild_generation)
        .and_then(|_| file.as_file().sync_all())
        .map_err(|_| "cannot persist index rebuild generation")?;
    file.persist(sidecar(config, ".generation"))
        .map_err(|_| "cannot persist index rebuild generation")?;
    std::fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| "cannot persist index rebuild generation".to_owned())
}

/// The caller must hold the exclusive index lock for the entire reset/open sequence.
pub(super) fn remove_cache(config: &IndexConfig) -> Result<(), String> {
    for path in [
        config.database_file.clone(),
        sidecar(config, "-journal"),
        sidecar(config, "-wal"),
        sidecar(config, "-shm"),
        config.status_file.clone(),
    ] {
        match std::fs::remove_file(path) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err("cannot remove derived index file".into()),
        }
    }
    Ok(())
}
