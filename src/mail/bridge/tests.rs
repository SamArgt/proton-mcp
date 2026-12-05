//! Synthetic, local STARTTLS IMAP server: no Proton account or real messages.
use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use tokio_rustls::TlsAcceptor;

const HEADER: &str = "From: Robot <robot@example.org>\r\nTo: Person <person@example.org>\r\nSubject: =?UTF-8?B?RmFjdHVyZSDDqQ==?=\r\nDate: Mon, 30 Nov 2026 09:15:00 +0000\r\n\r\n";
const TEXT_MIME: &str =
    "Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n";
const PDF_MIME: &str = "Content-Type: application/pdf\r\nContent-Disposition: attachment; filename*=utf-8''facture-%C3%A9.pdf\r\n\r\n";
const TEXT: &str = "Qm9uam91ciDDqQ==";
// The PDF is advertised as 100 MB, but the fixture never sends its body.
const STRUCTURE: &str = "(((\"TEXT\" \"PLAIN\" (\"CHARSET\" \"UTF-8\") NIL NIL \"BASE64\" 16 1)(\"TEXT\" \"HTML\" NIL NIL NIL \"7BIT\" 30 1) \"ALTERNATIVE\")(\"APPLICATION\" \"PDF\" (\"NAME\" \"invoice.pdf\") NIL NIL \"BASE64\" 100000000 NIL (\"ATTACHMENT\" (\"FILENAME\" \"invoice.pdf\"))) \"MIXED\")";

struct State {
    commands: Mutex<Vec<String>>,
    generation: AtomicU32,
    next_uid: AtomicU32,
    vanish: AtomicU32,
    delay: AtomicBool,
    fetch_started: AtomicUsize,
    active: AtomicUsize,
}
struct Fixture {
    adapter: MailAdapter,
    state: Arc<State>,
    _dir: tempfile::TempDir,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Fixture {
    async fn new() -> Self {
        let mut params = rcgen::CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params.key_usages = vec![
            rcgen::KeyUsagePurpose::DigitalSignature,
            rcgen::KeyUsagePurpose::KeyEncipherment,
            rcgen::KeyUsagePurpose::KeyCertSign,
        ];
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        let signing_key = rcgen::KeyPair::generate().unwrap();
        let cert = params.self_signed(&signing_key).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("cert.pem"), cert.pem()).unwrap();
        std::fs::write(
            dir.path().join("credential.toml"),
            "username = 'synthetic-user'\npassword = 'synthetic-password'\n",
        )
        .unwrap();
        let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
        )
        .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(tls));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let adapter = MailAdapter::new(
            BridgeConfig {
                address: listener.local_addr().unwrap().to_string(),
                tls_server_name: "127.0.0.1".into(),
                certificate_file: dir.path().join("cert.pem"),
                credential_file: dir.path().join("credential.toml"),
            },
            "test-owner".into(),
            vec![42; 32],
        )
        .unwrap();
        let state = Arc::new(State {
            commands: Mutex::new(Vec::new()),
            generation: AtomicU32::new(7),
            next_uid: AtomicU32::new(43),
            vanish: AtomicU32::new(0),
            delay: AtomicBool::new(false),
            fetch_started: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
        });
        let server_state = state.clone();
        let task = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let state = server_state.clone();
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let _ = serve(stream, acceptor, state).await;
                });
            }
        });
        Self {
            adapter,
            state,
            _dir: dir,
            task,
        }
    }
    fn commands(&self) -> Vec<String> {
        self.state.commands.lock().unwrap().clone()
    }
    async fn reference(&self) -> String {
        self.adapter
            .search(SearchInput {
                limit: Some(1),
                ..Default::default()
            })
            .await
            .unwrap()
            .messages
            .remove(0)
            .message_ref
    }
}

async fn serve(stream: TcpStream, acceptor: TlsAcceptor, state: Arc<State>) -> io::Result<()> {
    let mut plain = BufReader::new(stream);
    plain
        .get_mut()
        .write_all(b"* OK synthetic IMAP ready\r\n")
        .await?;
    let mut line = String::new();
    plain.read_line(&mut line).await?;
    let (tag, command) = line.trim_end().split_once(' ').unwrap();
    state.commands.lock().unwrap().push(command.into());
    assert_eq!(command, "STARTTLS");
    plain
        .get_mut()
        .write_all(format!("{tag} OK upgrade\r\n").as_bytes())
        .await?;
    let stream = acceptor.accept(plain.into_inner()).await?;
    state.active.fetch_add(1, Ordering::SeqCst);
    struct Active(Arc<State>);
    impl Drop for Active {
        fn drop(&mut self) {
            self.0.active.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let _active = Active(state.clone());
    let mut stream = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 {
            break;
        }
        let (tag, command) = line.trim_end().split_once(' ').unwrap();
        state.commands.lock().unwrap().push(command.into());
        let mut output = String::new();
        if command.starts_with("LOGIN ") {
            // Authentication is only possible after the TLS handshake.
        } else if command.starts_with("LIST ") {
            output.push_str("* LIST (\\Noselect) \"/\" \"Folders\"\r\n* LIST () \"/\" \"INBOX\"\r\n* LIST () \"/\" \"Folders/Caf&AOk-\"\r\n");
        } else if command.starts_with("EXAMINE ") {
            output.push_str(&format!(
                "* {} EXISTS\r\n* OK [UIDVALIDITY {}] generation\r\n* OK [UIDNEXT {}] next\r\n",
                state
                    .next_uid
                    .load(Ordering::SeqCst)
                    .saturating_sub(1)
                    .min(42),
                state.generation.load(Ordering::SeqCst),
                state.next_uid.load(Ordering::SeqCst)
            ));
        } else if command.starts_with("UID SEARCH ") {
            let range = command
                .split(" UID ")
                .nth(1)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap();
            let ranges: Vec<(u32, u32)> = range
                .split(',')
                .map(|range| {
                    let (low, high) = range.split_once(':').unwrap_or((range, range));
                    (low.parse().unwrap(), high.parse().unwrap())
                })
                .collect();
            output.push_str("* SEARCH");
            if !command.contains("no-match") {
                for uid in 1..=42 {
                    if ranges.iter().any(|(low, high)| uid >= *low && uid <= *high)
                        && uid != state.vanish.load(Ordering::SeqCst)
                    {
                        output.push_str(&format!(" {uid}"));
                    }
                }
            }
            output.push_str("\r\n");
        } else if let Some(rest) = command.strip_prefix("UID FETCH ") {
            state.fetch_started.fetch_add(1, Ordering::SeqCst);
            if state.delay.load(Ordering::SeqCst) {
                // Wait for the client to close while the response is outstanding.
                let mut pending = String::new();
                let _ = stream.read_line(&mut pending).await;
                return Ok(());
            }
            let (uids, query) = rest.split_once(' ').unwrap();
            for uid in uids.split(',').map(|s| s.parse::<u32>().unwrap()) {
                if uid == state.vanish.load(Ordering::SeqCst) {
                    continue;
                }
                output.push_str(&format!("* 1 FETCH (UID {uid}"));
                if query.contains("BODYSTRUCTURE") {
                    output.push_str(&format!(" BODYSTRUCTURE {STRUCTURE}"));
                }
                if query.contains("INTERNALDATE") {
                    output.push_str(" INTERNALDATE \"30-Nov-2026 09:15:00 +0000\"");
                }
                if query.contains("BODY.PEEK[HEADER]") {
                    literal(&mut output, "HEADER", HEADER);
                }
                if query.contains("BODY.PEEK[1.1.MIME]") {
                    literal(&mut output, "1.1.MIME", TEXT_MIME);
                }
                if query.contains("BODY.PEEK[1.1]") {
                    literal(&mut output, "1.1", TEXT);
                }
                if query.contains("BODY.PEEK[2.MIME]") {
                    literal(&mut output, "2.MIME", PDF_MIME);
                }
                assert!(
                    !query.contains("BODY.PEEK[2]"),
                    "attachment payload requested"
                );
                assert!(
                    !query.contains("BODY[]") && !query.contains("RFC822"),
                    "whole message requested"
                );
                output.push_str(")\r\n");
            }
        } else {
            panic!("unexpected IMAP command: {command}");
        }
        output.push_str(&format!("{tag} OK complete\r\n"));
        stream.get_mut().write_all(output.as_bytes()).await?;
    }
    Ok(())
}
fn literal(output: &mut String, section: &str, value: &str) {
    output.push_str(&format!(
        " BODY[{section}]<0> {{{}}}\r\n{value}",
        value.len()
    ));
}

#[tokio::test]
async fn synthetic_starttls_reads_unicode_and_metadata_without_marking_seen() {
    let fixture = Fixture::new().await;
    let folders = fixture.adapter.list_folders().await.unwrap();
    assert_eq!(folders.folders.len(), 2);
    assert_eq!(folders.folders[1].name, "Folders/Café");
    let reference = fixture.reference().await;
    let read = fixture
        .adapter
        .read(MessageInput {
            message_ref: reference.clone(),
        })
        .await
        .unwrap();
    assert_eq!(read.envelope.subject.as_deref(), Some("Facture é"));
    assert_eq!(read.text, "Bonjour é");
    assert!(!read.truncated);
    let attachments = fixture
        .adapter
        .list_attachments(MessageInput {
            message_ref: reference,
        })
        .await
        .unwrap();
    assert_eq!(attachments.attachments.len(), 1);
    assert_eq!(
        attachments.attachments[0].filename.as_deref(),
        Some("facture-é.pdf")
    );
    assert_eq!(attachments.attachments[0].size_bytes, 100_000_000);
    assert_eq!(attachments.attachments[0].mime_type, "application/pdf");
    for command in fixture.commands() {
        assert!(
            !command.starts_with("SELECT")
                && !command.contains("STORE")
                && !command.contains("BODY[")
        );
    }
}

#[tokio::test]
async fn search_cursor_is_stable_across_arrivals_and_continues_after_expunge() {
    let fixture = Fixture::new().await;
    fixture.state.vanish.store(42, Ordering::SeqCst);
    let page = fixture
        .adapter
        .search(SearchInput {
            limit: Some(2),
            ..Default::default()
        })
        .await
        .unwrap();
    let uids: Vec<_> = page
        .messages
        .iter()
        .map(|m| {
            fixture
                .adapter
                .references
                .message(&m.message_ref)
                .unwrap()
                .2
        })
        .collect();
    assert_eq!(uids, vec![41, 40]); // vanished UID 42 must not skip the rest of its partial batch.
    fixture.state.next_uid.store(1000, Ordering::SeqCst);
    let page = fixture
        .adapter
        .search(SearchInput {
            limit: Some(2),
            cursor: page.next_cursor,
            ..Default::default()
        })
        .await
        .unwrap();
    let uids: Vec<_> = page
        .messages
        .iter()
        .map(|m| {
            fixture
                .adapter
                .references
                .message(&m.message_ref)
                .unwrap()
                .2
        })
        .collect();
    assert_eq!(uids, vec![39, 38]);
    let wrong = fixture
        .adapter
        .search(SearchInput {
            subject: Some("changed".into()),
            cursor: page.next_cursor,
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(wrong, MailError::InvalidReference);
}

#[tokio::test]
async fn empty_bounded_search_has_a_continuation() {
    let fixture = Fixture::new().await;
    fixture.state.next_uid.store(8193, Ordering::SeqCst);
    let page = fixture
        .adapter
        .search(SearchInput {
            subject: Some("no-match".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(page.messages.is_empty());
    match fixture
        .adapter
        .references
        .verify(page.next_cursor.as_deref().unwrap())
        .unwrap()
    {
        Reference::Cursor { next_uid, .. } => assert_eq!(next_uid, 4096),
        _ => panic!(),
    }
    assert_eq!(
        fixture
            .commands()
            .iter()
            .filter(|c| c.starts_with("UID SEARCH"))
            .count(),
        8
    );
}

#[tokio::test]
async fn references_bind_folder_and_reject_generation_change_and_missing_uid() {
    let fixture = Fixture::new().await;
    let reference = fixture.reference().await;
    let folder = fixture.adapter.references.sign(Reference::Folder {
        folder: "Folders/Caf&AOk-".into(),
    });
    let other = fixture
        .adapter
        .search(SearchInput {
            folder_ref: Some(folder),
            limit: Some(1),
            ..Default::default()
        })
        .await
        .unwrap()
        .messages
        .remove(0)
        .message_ref;
    assert_ne!(reference, other);
    fixture.state.generation.store(8, Ordering::SeqCst);
    assert_eq!(
        fixture
            .adapter
            .read(MessageInput {
                message_ref: reference.clone()
            })
            .await
            .unwrap_err(),
        MailError::StaleReference
    );
    fixture.state.generation.store(7, Ordering::SeqCst);
    fixture.state.vanish.store(42, Ordering::SeqCst);
    assert_eq!(
        fixture
            .adapter
            .read(MessageInput {
                message_ref: reference
            })
            .await
            .unwrap_err(),
        MailError::MessageNotFound
    );
}

#[tokio::test]
async fn certificate_mismatch_terminates_before_login() {
    let mut fixture = Fixture::new().await;
    fixture.adapter.config.tls_server_name = "wrong.example.org".into();
    assert_eq!(
        fixture.adapter.list_folders().await.unwrap_err(),
        MailError::Unavailable
    );
    assert!(!fixture.commands().iter().any(|c| c.starts_with("LOGIN")));
}

#[tokio::test]
async fn timeout_and_cancellation_drop_the_session_and_release_the_permit() {
    let mut fixture = Fixture::new().await;
    let reference = fixture.reference().await;
    fixture.state.delay.store(true, Ordering::SeqCst);
    fixture.adapter.limits.deadline = Duration::from_millis(100);
    assert_eq!(
        fixture
            .adapter
            .read(MessageInput {
                message_ref: reference.clone()
            })
            .await
            .unwrap_err(),
        MailError::Unavailable
    );
    assert_eq!(fixture.adapter.limits.semaphore.available_permits(), 4);
    fixture.adapter.limits.deadline = Duration::from_secs(30);
    let adapter = fixture.adapter.clone();
    let before = fixture.state.fetch_started.load(Ordering::SeqCst);
    let task = tokio::spawn(async move {
        adapter
            .read(MessageInput {
                message_ref: reference,
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(1), async {
        while fixture.state.fetch_started.load(Ordering::SeqCst) == before {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    task.abort();
    let _ = task.await;
    tokio::time::timeout(Duration::from_secs(1), async {
        while fixture.state.active.load(Ordering::SeqCst) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(fixture.adapter.limits.semaphore.available_permits(), 4);
}

#[test]
fn validates_filters_and_modified_utf7() {
    assert_eq!(decode_folder("A&-B Caf&AOk-").unwrap(), "A&B Café");
    assert_eq!(quote("a\"b\\c").unwrap(), "\"a\\\"b\\\\c\"");
    for value in ["\r\nUID STORE 1 +FLAGS \\Seen", "\0", ""] {
        assert_eq!(quote(value).unwrap_err(), MailError::InvalidArguments);
    }
    for value in ["2026-02-30", "2026-1-01", "nonsense"] {
        assert_eq!(date(value).unwrap_err(), MailError::InvalidArguments);
    }
    assert!(
        search_filters(&SearchInput {
            limit: Some(51),
            ..Default::default()
        })
        .is_err()
    );
    let (query, _, _) = search_filters(&SearchInput {
        recipient: Some("person@example.org".into()),
        unread: Some(true),
        ..Default::default()
    })
    .unwrap();
    assert!(query.contains("OR TO") && query.contains("CC") && query.contains("UNSEEN"));
}

#[tokio::test]
async fn indexed_search_decodes_mime_resumes_and_validates_live_mail() {
    let mut fixture = Fixture::new().await;
    fixture.state.next_uid.store(5, Ordering::SeqCst);
    let config = crate::index::IndexConfig {
        enabled: true,
        database_file: fixture._dir.path().join("index.db"),
        key_file: fixture._dir.path().join("index.key"),
        status_file: fixture._dir.path().join("status.json"),
        batch_size: 2,
        batches_per_cycle: 1,
        ..Default::default()
    };
    let index = crate::index::Index::open(config, "test-owner".into())
        .await
        .unwrap();
    fixture.adapter = fixture.adapter.clone().with_index(index.clone());
    fixture.adapter.index_cycle(&index).await.unwrap();
    let input = SearchInput {
        query: Some("bonjour".into()),
        limit: Some(1),
        ..Default::default()
    };
    let first = fixture.adapter.search(input.clone()).await.unwrap();
    assert_eq!(first.messages.len(), 1);
    assert_eq!(first.messages[0].snippet.as_deref(), Some("Bonjour é"));
    assert_eq!(first.index.as_ref().unwrap().pending, 2);
    let cursor = first.next_cursor.clone().unwrap();
    // Adding the remainder of the backfill must not insert new results into this snapshot.
    fixture.state.next_uid.store(6, Ordering::SeqCst);
    fixture.adapter.index_cycle(&index).await.unwrap();
    let second = fixture
        .adapter
        .search(SearchInput {
            cursor: Some(cursor.clone()),
            ..input.clone()
        })
        .await
        .unwrap();
    assert_eq!(second.messages.len(), 1);
    assert!(second.next_cursor.is_none());
    let fresh = fixture
        .adapter
        .search(SearchInput {
            limit: Some(10),
            ..input.clone()
        })
        .await
        .unwrap();
    assert_eq!(fresh.messages.len(), 5);
    assert_eq!(fresh.index.unwrap().pending, 0);
    // Expunged messages are never returned even before the next reconciliation.
    fixture.state.vanish.store(5, Ordering::SeqCst);
    let live = fixture.adapter.search(input.clone()).await.unwrap();
    assert!(live.messages.is_empty());
    assert!(live.next_cursor.is_some());
    assert_eq!(
        fixture
            .adapter
            .search(SearchInput {
                query: Some("different".into()),
                cursor: Some(cursor.clone()),
                ..input.clone()
            })
            .await
            .unwrap_err(),
        MailError::InvalidReference
    );
    fixture.state.generation.store(8, Ordering::SeqCst);
    assert_eq!(
        fixture
            .adapter
            .search(SearchInput {
                cursor: Some(cursor),
                ..input
            })
            .await
            .unwrap_err(),
        MailError::StaleReference
    );
    let commands = fixture.commands();
    assert!(
        commands.iter().all(|c| !c.starts_with("SELECT ")
            && !c.contains("STORE")
            && !c.contains("BODY.PEEK[2]"))
    );
}

#[tokio::test]
async fn indexed_cursors_expire_across_rebuild_restore_and_restart() {
    let mut fixture = Fixture::new().await;
    fixture.state.next_uid.store(5, Ordering::SeqCst);
    let base_adapter = fixture.adapter.clone();
    let input = SearchInput {
        query: Some("bonjour".into()),
        limit: Some(1),
        ..Default::default()
    };
    for recovery in ["rebuild", "restore", "restart"] {
        let directory = fixture._dir.path().join(recovery);
        let config = crate::index::IndexConfig {
            enabled: true,
            database_file: directory.join("index.db"),
            key_file: directory.join("index.key"),
            status_file: directory.join("status.json"),
            ..Default::default()
        };
        let index = crate::index::Index::open(config.clone(), "test-owner".into())
            .await
            .unwrap();
        base_adapter.index_cycle(&index).await.unwrap();
        drop(index);
        // Back up a closed database before its first search snapshot is allocated.
        let backup = std::fs::read(&config.database_file).unwrap();
        let key = std::fs::read(&config.key_file).unwrap();
        let index = crate::index::Index::open(config.clone(), "test-owner".into())
            .await
            .unwrap();
        fixture.adapter = base_adapter.clone().with_index(index.clone());
        let first = fixture.adapter.search(input.clone()).await.unwrap();
        let old_cursor = first.next_cursor.unwrap();
        let mut old_reference = fixture.adapter.references.verify(&old_cursor).unwrap();
        let Reference::IndexCursor {
            session: old_session,
            nonce: old_nonce,
            ..
        } = old_reference.clone()
        else {
            panic!("expected indexed cursor");
        };
        // Recreate the signed payload emitted before instance nonces were added.
        if let Reference::IndexCursor { nonce, .. } = &mut old_reference {
            *nonce = None;
        }
        let legacy_cursor = fixture.adapter.references.sign(old_reference);
        fixture.adapter = base_adapter.clone();
        drop(index);
        match recovery {
            "rebuild" => crate::index::Index::rebuild(config.clone()).await.unwrap(),
            "restore" => std::fs::write(&config.database_file, &backup).unwrap(),
            "restart" => (),
            _ => unreachable!(),
        }
        assert_eq!(std::fs::read(&config.key_file).unwrap(), key);
        let index = crate::index::Index::open(config, "test-owner".into())
            .await
            .unwrap();
        fixture.adapter = base_adapter.clone().with_index(index.clone());
        if recovery == "rebuild" {
            fixture.adapter.index_cycle(&index).await.unwrap();
        }
        let fresh = fixture.adapter.search(input.clone()).await.unwrap();
        let new_cursor = fresh.next_cursor.unwrap();
        let Reference::IndexCursor {
            session: new_session,
            nonce: new_nonce,
            ..
        } = fixture.adapter.references.verify(&new_cursor).unwrap()
        else {
            panic!("expected indexed cursor");
        };
        if recovery != "restart" {
            assert_eq!(
                old_session, new_session,
                "{recovery} must reproduce ID reuse"
            );
        }
        assert_ne!(old_nonce, new_nonce);
        let commands = fixture.commands().len();
        for (request, expected) in [
            (
                SearchInput {
                    cursor: Some(old_cursor.clone()),
                    ..input.clone()
                },
                MailError::CursorExpired,
            ),
            (
                SearchInput {
                    cursor: Some(legacy_cursor),
                    ..input.clone()
                },
                MailError::CursorExpired,
            ),
            (
                SearchInput {
                    query: Some("different".into()),
                    cursor: Some(old_cursor.clone()),
                    ..input.clone()
                },
                MailError::InvalidReference,
            ),
            (
                SearchInput {
                    folder_ref: Some(fixture.adapter.references.sign(Reference::Folder {
                        folder: "Archive".into(),
                    })),
                    cursor: Some(old_cursor),
                    ..input.clone()
                },
                MailError::InvalidReference,
            ),
        ] {
            assert_eq!(fixture.adapter.search(request).await.unwrap_err(), expected);
            assert_eq!(fixture.commands().len(), commands, "rejected before IMAP");
        }
        let second = fixture
            .adapter
            .search(SearchInput {
                cursor: Some(new_cursor),
                ..input.clone()
            })
            .await
            .unwrap();
        assert_eq!(second.messages.len(), 1);
        assert_ne!(
            second.messages[0].message_ref,
            fresh.messages[0].message_ref
        );
        fixture.adapter = base_adapter.clone();
    }
}

#[tokio::test]
async fn query_requires_index_and_live_bridge() {
    let mut fixture = Fixture::new().await;
    let input = SearchInput {
        query: Some("hello".into()),
        ..Default::default()
    };
    assert_eq!(
        fixture.adapter.search(input.clone()).await.unwrap_err(),
        MailError::IndexUnavailable
    );
    let config = crate::index::IndexConfig {
        enabled: true,
        database_file: fixture._dir.path().join("index.db"),
        key_file: fixture._dir.path().join("index.key"),
        status_file: fixture._dir.path().join("status.json"),
        ..Default::default()
    };
    let index = crate::index::Index::open(config, "test-owner".into())
        .await
        .unwrap();
    fixture.adapter = fixture.adapter.clone().with_index(index);
    fixture.task.abort();
    let _ = (&mut fixture.task).await;
    assert_eq!(
        fixture.adapter.search(input).await.unwrap_err(),
        MailError::Unavailable
    );
}
