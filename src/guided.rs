//! Load published Bridge mailbox snapshots and maintain persistent MCP keys.
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{auth::StaticTokenConfig, config::Config};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// Publish a complete key without replacing a key created by another process.
pub fn ensure_key(path: &Path) -> Result<(), String> {
    if path.try_exists().map_err(|_| "cannot inspect guided key")? {
        return Ok(());
    }
    let mut random = [0u8; 32];
    File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut random))
        .map_err(|_| "cannot generate guided key")?;
    let encoded = random.map(|v| format!("{v:02x}")).concat();
    let parent = path.parent().ok_or("invalid guided key path")?;
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|_| "cannot create key directory")?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|_| "cannot stage guided key")?;
    tmp.write_all(encoded.as_bytes())
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|_| "cannot write guided key")?;
    match tmp.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(_) => Err("cannot publish guided key".into()),
    }
}

/// Publish only the MCP token to the dashboard's separate read-only volume.
#[cfg(test)]
pub fn publish_dashboard_token(
    config: Option<&StaticTokenConfig>,
    path: &Path,
) -> Result<(), String> {
    publish_dashboard_token_with_limit(
        config,
        path,
        crate::auth::AuthLimits::default().max_token_bytes,
    )
}

pub fn publish_dashboard_token_with_limit(
    config: Option<&StaticTokenConfig>,
    path: &Path,
    max_token_bytes: usize,
) -> Result<(), String> {
    let Some(config) = config else {
        return match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(_) => Err("cannot clear dashboard token".into()),
        };
    };
    let token = config
        .read_token_with_limit(max_token_bytes)
        .map_err(|error| error.to_string())?;
    let parent = path.parent().ok_or("invalid dashboard token path")?;
    let mut tmp =
        tempfile::NamedTempFile::new_in(parent).map_err(|_| "cannot stage dashboard token")?;
    tmp.write_all(token.as_bytes())
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|_| "cannot write dashboard token")?;
    tmp.persist(path)
        .map_err(|_| "cannot publish dashboard token")?;
    Ok(())
}

#[derive(Deserialize)]
struct Mailbox {
    bridge_version: Option<String>,
    port: u16,
    smtp_port: u16,
    sender: String,
    owner_hash: String,
}

/// Retry a whole immutable generation when publication races any file read.
/// Errors in a stable generation remain fatal rather than spinning on bad state.
fn read_snapshot<T>(
    root: &Path,
    read: impl FnOnce(&Path) -> Result<T, String>,
) -> Result<Option<(PathBuf, T)>, String> {
    let generation = match fs::read_link(root.join("current")) {
        Ok(name)
            if name.components().count() == 1
                && name
                    .to_str()
                    .is_some_and(|s| s.starts_with("mail-") && s.len() < 80) =>
        {
            name
        }
        Ok(_) => return Err("invalid guided mailbox generation".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("cannot access guided mailbox generation".into()),
    };
    let result = read(&root.join(&generation));
    match fs::read_link(root.join("current")) {
        Ok(current) if current != generation => Ok(None),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err("cannot access guided mailbox generation".into()),
        Ok(_) => result.map(|value| Some((generation, value))),
    }
}

pub(crate) async fn activate(
    config: &mut Config,
    root: &Path,
) -> Result<(String, PathBuf, crate::mail::BridgeMaterial), String> {
    let (generation, (mailbox, bridge, material)) = loop {
        let root = root.to_owned();
        let mut bridge = config.bridge.clone();
        let mail_limits = config.mail.clone();
        let mailbox_limit = config.guided.mailbox_file_bytes;
        let loaded = tokio::task::spawn_blocking(move || {
            read_snapshot(&root, |dir| {
                let bytes = crate::config::read_bounded(
                    &dir.join("mailbox.json"),
                    mailbox_limit,
                    "guided mailbox",
                )?;
                let mailbox: Mailbox =
                    serde_json::from_slice(&bytes).map_err(|_| "invalid guided mailbox")?;
                if mailbox.bridge_version.as_ref().is_some_and(|v| {
                    v.len() > 64
                        || !v.starts_with('v')
                        || !v[1..].split('.').all(|part| {
                            !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
                        })
                }) || mailbox.smtp_port == 0
                    || !crate::mail::write::valid_sender(&mailbox.sender)
                    || mailbox.port == 0
                    || mailbox.owner_hash.len() != 64
                    || !mailbox.owner_hash.bytes().all(|c| c.is_ascii_hexdigit())
                {
                    return Err("invalid guided mailbox identity or port".into());
                }
                bridge.address = format!("127.0.0.1:{}", mailbox.port);
                bridge.tls_server_name = "127.0.0.1".into();
                bridge.certificate_file = dir.join("cert.pem");
                bridge.credential_file = dir.join("credential.toml");
                let material = crate::mail::BridgeMaterial::load(&bridge, &mail_limits)?;
                Ok((mailbox, bridge, material))
            })
        })
        .await
        .map_err(|_| "cannot load guided mailbox")??;
        if let Some(loaded) = loaded {
            break loaded;
        }
        tokio::time::sleep(Duration::from_millis(config.guided.poll_interval_ms)).await;
    };
    // A replacement Bridge volume must never make old references valid for a different account.
    let mut hash = Sha256::new();
    hash.update(config.mailbox_owner.as_bytes());
    hash.update([0]);
    hash.update(mailbox.owner_hash.as_bytes());
    config.write.smtp_address = format!("127.0.0.1:{}", mailbox.smtp_port);
    config.write.sender = mailbox.sender;
    config.index.bridge_version = mailbox.bridge_version;
    config.bridge = bridge;
    Ok((format!("{:x}", hash.finalize()), generation, material))
}

/// End this MCP process when Bridge publishes a replacement. Compose starts it
/// with the new immutable snapshot. The dashboard and Bridge keep running.
pub async fn wait_for_replacement(root: &Path, loaded: &Path, poll_interval_ms: u64) {
    let link = root.join("current");
    loop {
        if fs::read_link(&link).is_ok_and(|current| current != loaded) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(poll_interval_ms)).await;
    }
}

#[cfg(all(unix, test))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn dashboard_copy_preserves_persistent_keys_and_tracks_token_changes() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("keys");
        let published = temp.path().join("dashboard");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&published).unwrap();
        let reference = source.join("reference-key");
        fs::write(&reference, b"synthetic-reference-key-not-for-dashboard").unwrap();
        let config = StaticTokenConfig {
            token_file: source.join("mcp-token"),
        };
        let target = published.join("mcp-token");
        for token in [
            "synthetic-first-mcp-token-at-least-32-chars",
            "synthetic-replacement-mcp-token-at-least-32-chars",
        ] {
            fs::write(&config.token_file, format!("{token}\n")).unwrap();
            publish_dashboard_token(Some(&config), &target).unwrap();
            assert_eq!(fs::read_to_string(&target).unwrap(), token);
            assert_eq!(
                fs::metadata(&target).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(fs::read_dir(&published).unwrap().count(), 1);
            assert_eq!(
                fs::read(&reference).unwrap(),
                b"synthetic-reference-key-not-for-dashboard"
            );
        }
        publish_dashboard_token(None, &target).unwrap();
        publish_dashboard_token(None, &target).unwrap();
        assert!(!target.exists());
        assert!(config.token_file.exists());
        fs::write(&config.token_file, "invalid secret").unwrap();
        assert!(publish_dashboard_token(Some(&config), &target).is_err());
        assert!(!target.exists());
    }

    #[tokio::test]
    async fn repeated_start_preserves_keys_and_binds_references_to_the_exported_owner() {
        let temp = tempfile::tempdir().unwrap();
        let key = temp.path().join("reference-key");
        ensure_key(&key).unwrap();
        let first = fs::read(&key).unwrap();
        ensure_key(&key).unwrap();
        assert_eq!(first, fs::read(&key).unwrap());
        assert_eq!(fs::metadata(key).unwrap().permissions().mode() & 0o077, 0);
        let gen_dir = temp.path().join("mail-test");
        fs::create_dir(&gen_dir).unwrap();
        fs::write(gen_dir.join("cert.pem"), b"synthetic certificate").unwrap();
        fs::write(
            gen_dir.join("credential.toml"),
            b"username='synthetic'\npassword='synthetic'\n",
        )
        .unwrap();
        symlink("mail-test", temp.path().join("current")).unwrap();
        let mut owners = Vec::new();
        for digit in ["a", "b"] {
            fs::write(
                gen_dir.join("mailbox.json"),
                serde_json::json!({"port": 2143, "smtp_port": 2025, "sender": "me@example.org", "owner_hash": digit.repeat(64), "bridge_version":"v3.27.2"}).to_string(),
            )
            .unwrap();
            let mut config: Config =
                toml::from_str(include_str!("../deploy/config.example.toml")).unwrap();
            let (owner, generation, _) = activate(&mut config, temp.path()).await.unwrap();
            assert_eq!(config.index.bridge_version.as_deref(), Some("v3.27.2"));
            owners.push(owner);
            assert_eq!(generation, Path::new("mail-test"));
            assert_eq!(config.bridge.address, "127.0.0.1:2143");
            assert_eq!(config.bridge.certificate_file, gen_dir.join("cert.pem"));
        }
        assert_ne!(owners[0], owners[1]);
        symlink("mail-replacement", temp.path().join("next")).unwrap();
        fs::rename(temp.path().join("next"), temp.path().join("current")).unwrap();
        tokio::time::timeout(
            Duration::from_secs(1),
            wait_for_replacement(temp.path(), Path::new("mail-test"), 1000),
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn rotation_retries_the_complete_snapshot_and_loaded_material_survives_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        for name in ["mail-old", "mail-new"] {
            let dir = temp.path().join(name);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("mailbox.json"), serde_json::json!({"port":1143,"smtp_port":1025,"sender":"synthetic@example.invalid","owner_hash":"a".repeat(64)}).to_string()).unwrap();
            fs::write(dir.join("cert.pem"), cert.cert.pem()).unwrap();
            fs::write(
                dir.join("credential.toml"),
                "username='synthetic'\npassword='synthetic-password'\n",
            )
            .unwrap();
        }
        symlink("mail-old", temp.path().join("current")).unwrap();
        let raced = read_snapshot(temp.path(), |dir| {
            let _metadata = fs::read(dir.join("mailbox.json")).unwrap();
            symlink("mail-new", temp.path().join("next")).unwrap();
            fs::rename(temp.path().join("next"), temp.path().join("current")).unwrap();
            fs::remove_dir_all(dir).unwrap();
            fs::read(dir.join("credential.toml")).map_err(|_| "removed during rotation".into())
        })
        .unwrap();
        assert!(raced.is_none());
        let mut config: Config =
            toml::from_str(include_str!("../deploy/config.example.toml")).unwrap();
        let (owner, generation, material) = activate(&mut config, temp.path()).await.unwrap();
        assert_eq!(generation, Path::new("mail-new"));
        fs::remove_dir_all(temp.path().join(&generation)).unwrap();
        // Construction validates the captured certificate and credentials; it
        // must never reopen the removed generation after activation.
        crate::mail::MailAdapter::from_material(
            config.bridge,
            owner.clone(),
            vec![7; 32],
            crate::index::Index::for_test(temp.path(), &owner).await,
            config.mail,
            material,
        )
        .unwrap();
        assert!(read_snapshot(temp.path(), |_| Err::<(), _>("stable failure".into())).is_err());
    }
}
