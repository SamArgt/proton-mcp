//! Scripted local IMAP/SMTP peers with synthetic mail and pinned certificates.
use super::*;
use crate::{
    auth::Permissions,
    mail::{compose, write::*},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use tokio_rustls::TlsAcceptor;

struct TestPeer {
    adapter: MailAdapter,
    task: tokio::task::JoinHandle<Vec<String>>,
    _dir: tempfile::TempDir,
}
struct Step {
    prefix: String,
    reply: String,
    literal: bool,
}
fn step(prefix: &str, reply: &str) -> Step {
    Step {
        prefix: prefix.into(),
        reply: reply.into(),
        literal: false,
    }
}
fn ok(prefix: &str) -> Step {
    step(prefix, "{tag} OK done\r\n")
}
fn caps() -> Step {
    step(
        "CAPABILITY",
        "* CAPABILITY IMAP4rev1 MOVE UIDPLUS\r\n{tag} OK done\r\n",
    )
}
fn folders() -> Step {
    step(
        "LIST",
        "* LIST () \"/\" INBOX\r\n* LIST (\\Drafts) \"/\" Drafts\r\n* LIST (\\Trash) \"/\" Trash\r\n* LIST () \"/\" Archive\r\n* LIST () \"/\" \"Labels/Work\"\r\n{tag} OK done\r\n",
    )
}
fn select(prefix: &str) -> Step {
    step(
        prefix,
        "* 1 EXISTS\r\n* OK [UIDVALIDITY 7] generation\r\n* OK [UIDNEXT 50] next\r\n{tag} OK [READ-WRITE] selected\r\n",
    )
}
fn flags(uid: u32, value: &str) -> Step {
    step(
        &format!("UID FETCH {uid} (UID FLAGS)"),
        &format!("* 1 FETCH (UID {uid} FLAGS ({value}))\r\n{{tag}} OK done\r\n"),
    )
}
fn draft_fetch(uid: u32, raw: &[u8], seen: bool) -> Step {
    step(
        &format!("UID FETCH {uid} (UID FLAGS RFC822.SIZE BODY.PEEK[]"),
        &format!(
            "* 1 FETCH (UID {uid} FLAGS (\\Draft {}) RFC822.SIZE {} BODY[] {{{}}}\r\n{})\r\n{{tag}} OK done\r\n",
            if seen { "\\Seen" } else { "" },
            raw.len(),
            raw.len(),
            std::str::from_utf8(raw).unwrap()
        ),
    )
}
fn append(uid: u32) -> Step {
    Step {
        prefix: "APPEND \"Drafts\" (\\Draft \\Seen)".into(),
        reply: format!("{{tag}} OK [APPENDUID 7 {uid}] created\r\n"),
        literal: true,
    }
}
fn content() -> DraftContent {
    DraftContent {
        to: vec!["to@example.org".into()],
        cc: vec![],
        bcc: vec!["hidden@example.org".into()],
        subject: "Synthetic draft".into(),
        body: "Synthetic body".into(),
    }
}
impl TestPeer {
    async fn new(mut steps: Vec<Step>, smtp: bool, config: WriteConfig) -> Self {
        let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("cert.pem"), cert.cert.pem()).unwrap();
        std::fs::write(
            dir.path().join("credential.toml"),
            "username='synthetic'\npassword='synthetic-only'\n",
        )
        .unwrap();
        let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let bridge = BridgeConfig {
            address: address.clone(),
            tls_server_name: "127.0.0.1".into(),
            certificate_file: dir.path().join("cert.pem"),
            credential_file: dir.path().join("credential.toml"),
        };
        let state = if config.permissions.send {
            Some(
                crate::storage::State::open(
                    dir.path().join("state"),
                    dir.path().join("keys/state-key"),
                    "owner".into(),
                )
                .await
                .unwrap(),
            )
        } else {
            None
        };
        let adapter = MailAdapter::new(
            bridge,
            "owner".into(),
            vec![7; 32],
            crate::index::Index::for_test(dir.path(), "owner").await,
        )
        .unwrap()
        .with_writes(
            WriteConfig {
                sender: "me@example.org".into(),
                smtp_address: address,
                ..config
            },
            "owner".into(),
            vec![7; 32],
            state,
        )
        .unwrap();
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut plain = BufReader::new(stream);
            let mut line = String::new();
            if smtp {
                plain
                    .get_mut()
                    .write_all(b"220 synthetic\r\n")
                    .await
                    .unwrap();
                plain.read_line(&mut line).await.unwrap();
                assert_eq!(line, "EHLO proton-mcp.invalid\r\n");
                plain
                    .get_mut()
                    .write_all(b"250-synthetic\r\n250 STARTTLS\r\n")
                    .await
                    .unwrap();
                line.clear();
                plain.read_line(&mut line).await.unwrap();
                assert_eq!(line, "STARTTLS\r\n");
                plain.get_mut().write_all(b"220 upgrade\r\n").await.unwrap();
            } else {
                plain
                    .get_mut()
                    .write_all(b"* OK synthetic\r\n")
                    .await
                    .unwrap();
                plain.read_line(&mut line).await.unwrap();
                let tag = line.split_once(' ').unwrap().0;
                plain
                    .get_mut()
                    .write_all(format!("{tag} OK upgrade\r\n").as_bytes())
                    .await
                    .unwrap();
                steps.insert(0, ok("LOGIN"));
            }
            let Ok(stream) = TlsAcceptor::from(Arc::new(tls))
                .accept(plain.into_inner())
                .await
            else {
                return Vec::new();
            };
            let mut stream = BufReader::new(stream);
            let mut commands = Vec::new();
            for step in steps {
                line.clear();
                stream.read_line(&mut line).await.unwrap();
                let (tag, command) = if smtp {
                    ("", line.trim_end())
                } else {
                    line.trim_end().split_once(' ').unwrap()
                };
                assert!(
                    command.starts_with(&step.prefix),
                    "expected {}, received {}",
                    step.prefix,
                    command
                );
                commands.push(command.to_owned());
                if step.literal {
                    stream.get_mut().write_all(b"+ continue\r\n").await.unwrap();
                    let len = command
                        .rsplit_once('{')
                        .unwrap()
                        .1
                        .trim_end_matches('}')
                        .parse::<usize>()
                        .unwrap();
                    let mut raw = vec![0; len + 2];
                    stream.read_exact(&mut raw).await.unwrap();
                    // The synthetic server must not reuse the client's strict decoder.
                    let parsed = mail_parser::MessageParser::default()
                        .parse(&raw[..len])
                        .unwrap();
                    assert_eq!(
                        parsed.bcc().unwrap().first().unwrap().address(),
                        Some("hidden@example.org")
                    );
                }
                stream
                    .get_mut()
                    .write_all(
                        step.reply
                            .split('|')
                            .next()
                            .unwrap()
                            .replace("{tag}", tag)
                            .as_bytes(),
                    )
                    .await
                    .unwrap();
                if smtp && command == "DATA" {
                    let mut data = String::new();
                    loop {
                        line.clear();
                        stream.read_line(&mut line).await.unwrap();
                        if line == ".\r\n" {
                            break;
                        }
                        data.push_str(&line);
                    }
                    assert!(!data.contains("hidden@example.org"));
                    assert!(!data.contains("Bcc:"));
                    // A final pseudo-step is represented by the DATA reply after a separator.
                    commands.push(data);
                    if let Some((_, final_reply)) = step.reply.split_once('|') {
                        stream
                            .get_mut()
                            .write_all(final_reply.as_bytes())
                            .await
                            .unwrap();
                    }
                }
            }
            commands
        });
        Self {
            adapter,
            task,
            _dir: dir,
        }
    }
    fn reference(&self, folder: &str, uid: u32) -> String {
        self.adapter.references.sign(Reference::Message {
            folder: folder.into(),
            generation: 7,
            uid,
        })
    }
    fn folder(&self, name: &str) -> String {
        self.adapter.references.sign(Reference::Folder {
            folder: name.into(),
        })
    }
}
fn permissions() -> WriteConfig {
    WriteConfig {
        permissions: Permissions {
            write: true,
            read_state: true,
            send: false,
        },
        ..Default::default()
    }
}
#[tokio::test]
async fn flags_are_targeted_and_read_state_is_independent() {
    let mut peer = TestPeer::new(
        vec![
            select("SELECT \"INBOX\""),
            flags(1, "\\Seen"),
            ok("UID STORE 1 +FLAGS.SILENT (\\Flagged)"),
        ],
        false,
        permissions(),
    )
    .await;
    let reference = peer.reference("INBOX", 1);
    Arc::get_mut(peer.adapter.writes.as_mut().unwrap())
        .unwrap()
        .config
        .permissions
        .read_state = false;
    assert_eq!(
        peer.adapter
            .set_read_state(ReadStateInput {
                message_ref: reference.clone(),
                read: false
            })
            .await
            .unwrap_err(),
        MailError::PermissionDenied
    );
    let result = peer
        .adapter
        .set_starred(StarredInput {
            message_ref: reference,
            starred: true,
        })
        .await
        .unwrap();
    assert_eq!(result.outcome, "applied");
    let commands = peer.task.await.unwrap();
    assert!(
        commands
            .iter()
            .all(|c| !c.contains("EXPUNGE") && !c.contains("STORE 1 +FLAGS.SILENT (\\Seen)"))
    );
}
#[tokio::test]
async fn moves_return_uidplus_reference_and_trash_never_purges() {
    let peer = TestPeer::new(
        vec![
            folders(),
            select("SELECT \"INBOX\""),
            flags(1, ""),
            caps(),
            step(
                "UID MOVE 1 \"Trash\"",
                "* OK [COPYUID 7 1 42] moved\r\n{tag} OK done\r\n",
            ),
        ],
        false,
        permissions(),
    )
    .await;
    let result = peer
        .adapter
        .move_message(MoveInput {
            message_ref: peer.reference("INBOX", 1),
            destination_ref: peer.folder("Trash"),
        })
        .await
        .unwrap();
    assert_eq!(
        peer.adapter
            .references
            .message(&result.message_ref)
            .unwrap(),
        ("Trash".into(), 7, 42)
    );
    peer.task.await.unwrap();
    let peer = TestPeer::new(
        vec![folders(), select("SELECT \"Trash\""), flags(1, "")],
        false,
        permissions(),
    )
    .await;
    assert_eq!(
        peer.adapter
            .move_message(MoveInput {
                message_ref: peer.reference("Trash", 1),
                destination_ref: peer.folder("Trash")
            })
            .await
            .unwrap()
            .outcome,
        "unchanged"
    );
    peer.task.await.unwrap();
}
#[tokio::test]
async fn labels_remove_exact_copy_without_seen_or_expunge() {
    let peer = TestPeer::new(
        vec![
            folders(),
            caps(),
            select("SELECT \"INBOX\""),
            flags(1, ""),
            select("SELECT \"INBOX\""),
            flags(1, ""),
            step(
                "UID COPY 1 \"Labels/Work\"",
                "{tag} OK [COPYUID 7 1 42] copied\r\n",
            ),
            select("SELECT \"Labels/Work\""),
            flags(42, ""),
            step(
                "UID MOVE 42 \"INBOX\"",
                "{tag} OK [COPYUID 7 42 43] moved\r\n",
            ),
        ],
        false,
        permissions(),
    )
    .await;
    for folder in ["Trash", "Drafts"] {
        assert_eq!(
            peer.adapter
                .update_labels(LabelsInput {
                    message_ref: peer.reference(folder, 1),
                    add: vec![],
                    remove: vec![peer.folder("Labels/Work")]
                })
                .await
                .unwrap_err(),
            MailError::UnsupportedOperation
        );
    }
    let result = peer
        .adapter
        .update_labels(LabelsInput {
            message_ref: peer.reference("INBOX", 1),
            add: vec![],
            remove: vec![peer.folder("Labels/Work")],
        })
        .await
        .unwrap();
    assert_eq!(result.outcome, "applied");
    assert_eq!(
        peer.adapter
            .references
            .message(&result.message_ref)
            .unwrap(),
        ("INBOX".into(), 7, 43)
    );
    let commands = peer.task.await.unwrap();
    assert!(
        commands
            .iter()
            .all(|c| !c.contains("STORE") && !c.contains("EXPUNGE"))
    );
}
#[tokio::test]
async fn draft_revision_conflicts_and_unread_replacement_reject_before_append() {
    for seen in [true, false] {
        let raw = compose::encode(&content(), "me@example.org", "draft", true);
        let peer = TestPeer::new(
            vec![
                caps(),
                folders(),
                select("EXAMINE \"Drafts\""),
                draft_fetch(1, &raw, seen),
            ],
            false,
            permissions(),
        )
        .await;
        let reference = peer.reference("Drafts", 1);
        let revision = crate::mail::receipts::digest(&[7; 32], "owner", &reference, &raw);
        let error = peer
            .adapter
            .update_draft(UpdateDraftInput {
                message_ref: reference,
                expected_revision: if seen { "stale".into() } else { revision },
                patch: DraftPatch {
                    subject: Some("Changed".into()),
                    ..Default::default()
                },
            })
            .await
            .unwrap_err();
        assert_eq!(
            error,
            if seen {
                MailError::DraftConflict
            } else {
                MailError::UnsupportedOperation
            }
        );
        assert!(
            peer.task
                .await
                .unwrap()
                .iter()
                .all(|c| !c.starts_with("APPEND"))
        );
    }
}

// Bridge rebuilds the message after APPEND instead of returning the client's literal.
fn bridge_draft(id: &str, quoted_body: &str) -> Vec<u8> {
    format!(
        "References: <{id}@protonmail.internalid>\r\n\
         X-Pm-Internal-Id: {id}\r\n\
         From: \"Example Sender\" <me@example.org>\r\n\
         To: <to@example.org>\r\n\
         Bcc: <hidden@example.org>\r\n\
         Subject: Synthetic draft\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         Content-Transfer-Encoding: quoted-printable\r\n\r\n{quoted_body}"
    )
    .into_bytes()
}

#[tokio::test]
async fn draft_lf_matches_bridge_crlf_and_avoids_replacement() {
    let old = bridge_draft("old", "One\r\nTwo");
    let creator = TestPeer::new(
        vec![
            caps(),
            folders(),
            append(1),
            select("EXAMINE \"Drafts\""),
            draft_fetch(1, &old, true),
        ],
        false,
        permissions(),
    )
    .await;
    let mut draft = content();
    draft.body = "One\nTwo".into();
    let created = creator.adapter.create_draft(draft.clone()).await.unwrap();
    assert_eq!(created.outcome, "applied");
    assert_eq!(creator.adapter.refresh.pop().as_deref(), Some("Drafts"));
    creator.task.await.unwrap();

    let updater = TestPeer::new(
        vec![
            caps(),
            folders(),
            select("EXAMINE \"Drafts\""),
            draft_fetch(1, &old, true),
        ],
        false,
        permissions(),
    )
    .await;
    let result = updater
        .adapter
        .update_draft(UpdateDraftInput {
            message_ref: created.message_ref,
            expected_revision: created.revision.unwrap(),
            patch: DraftPatch {
                body: Some(draft.body.clone()),
                ..Default::default()
            },
        })
        .await
        .unwrap();
    assert_eq!(result.outcome, "unchanged");
    assert!(updater.adapter.refresh.pop().is_none());
    updater.task.await.unwrap();

    for body in ["One\rTwo", "One\nTwo\n", "One \nTwo"] {
        assert!(!draft.same_draft(&DraftContent {
            body: body.into(),
            ..draft.clone()
        }));
    }
}

#[tokio::test]
async fn bridge_draft_can_be_created_read_and_verified_before_retirement() {
    let old = bridge_draft("old", "Synthetic body");
    let creator = TestPeer::new(
        vec![
            caps(),
            folders(),
            append(1),
            select("EXAMINE \"Drafts\""),
            draft_fetch(1, &old, true),
        ],
        false,
        permissions(),
    )
    .await;
    let created = creator.adapter.create_draft(content()).await.unwrap();
    assert_eq!(created.outcome, "applied");
    creator.task.await.unwrap();

    let reader = TestPeer::new(
        vec![select("EXAMINE \"Drafts\""), draft_fetch(1, &old, true)],
        false,
        permissions(),
    )
    .await;
    let view = reader
        .adapter
        .read_draft(created.message_ref)
        .await
        .unwrap();
    assert_eq!(view.content, content());
    assert_eq!(view.revision, created.revision.unwrap());
    reader.task.await.unwrap();

    let new = bridge_draft("new", "Changed body with a literal =EF=BF=BD");
    let peer = TestPeer::new(
        vec![
            caps(),
            folders(),
            select("EXAMINE \"Drafts\""),
            draft_fetch(1, &old, true),
            append(2),
            select("EXAMINE \"Drafts\""),
            draft_fetch(2, &new, true),
            select("EXAMINE \"Drafts\""),
            draft_fetch(1, &old, true),
            select("SELECT \"Drafts\""),
            flags(1, "\\Draft \\Seen"),
            step(
                "UID MOVE 1 \"Trash\"",
                "{tag} OK [COPYUID 7 1 42] moved\r\n",
            ),
        ],
        false,
        permissions(),
    )
    .await;
    let result = peer
        .adapter
        .update_draft(UpdateDraftInput {
            message_ref: view.message_ref,
            expected_revision: view.revision.clone(),
            patch: DraftPatch {
                body: Some("Changed body with a literal �".into()),
                ..Default::default()
            },
        })
        .await
        .unwrap();
    assert_eq!(result.outcome, "applied");
    assert_eq!(
        peer.adapter
            .references
            .message(&result.message_ref)
            .unwrap(),
        ("Drafts".into(), 7, 2)
    );
    assert_ne!(result.revision.unwrap(), view.revision);
    assert_eq!(
        result.previous_message_ref.unwrap(),
        peer.reference("Trash", 42)
    );
    peer.task.await.unwrap();
}
#[tokio::test]
async fn smtp_disconnect_never_resubmits_and_bcc_is_envelope_only() {
    let config = WriteConfig {
        permissions: Permissions {
            send: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let peer = TestPeer::new(
        vec![
            step("EHLO", "250-synthetic\r\n250 AUTH PLAIN\r\n"),
            step("AUTH PLAIN ", "235 authenticated\r\n"),
            step("MAIL FROM:<me@example.org>", "250 sender\r\n"),
            step("RCPT TO:<to@example.org>", "250 recipient\r\n"),
            step("RCPT TO:<hidden@example.org>", "250 recipient\r\n"),
            step("DATA", "354 data\r\n"),
        ],
        true,
        config,
    )
    .await;
    let send = || SendInput {
        idempotency_key: "synthetic-send-key-0001".into(),
        content: content(),
    };
    assert_eq!(
        peer.adapter.send(send()).await.unwrap().outcome,
        SendOutcome::Unknown
    );
    assert!(peer.adapter.send(send()).await.unwrap().replayed);
    let mut changed = send();
    changed.content.body = "Changed".into();
    assert_eq!(
        peer.adapter.send(changed).await.unwrap_err(),
        MailError::ReceiptConflict
    );
    let commands = peer.task.await.unwrap();
    assert_eq!(commands.iter().filter(|c| c.as_str() == "DATA").count(), 1);
}

fn submission_steps(reject: bool) -> Vec<Step> {
    let mut steps = vec![
        step("EHLO", "250-synthetic\r\n250 AUTH PLAIN\r\n"),
        step("AUTH PLAIN ", "235 authenticated\r\n"),
        step("MAIL FROM:<me@example.org>", "250 sender\r\n"),
        step("RCPT TO:<to@example.org>", "250 recipient\r\n"),
    ];
    if reject {
        steps.push(step("RCPT TO:<hidden@example.org>", "550 rejected\r\n"));
    } else {
        steps.push(step("RCPT TO:<hidden@example.org>", "250 recipient\r\n"));
        steps.push(step("DATA", "354 data\r\n|250 accepted\r\n"));
    }
    steps
}

async fn search_view(fixture: &tests::Fixture, role: FolderRole) -> Vec<SearchMessage> {
    fixture
        .adapter
        .search(SearchInput {
            folder_role: Some(role),
            ..Default::default()
        })
        .await
        .unwrap()
        .messages
}

#[tokio::test]
async fn delayed_sent_visibility_does_not_require_a_second_submission() {
    let mut config = permissions();
    config.permissions.send = true;
    let peer = TestPeer::new(submission_steps(false), true, config).await;
    let fixture = tests::Fixture::delayed_view(&peer.adapter, "Sent").await;
    let adapter = &fixture.adapter;
    let send = || SendInput {
        idempotency_key: "synthetic-delayed-send".into(),
        content: DraftContent {
            subject: "Facture é".into(),
            ..content()
        },
    };
    let first = peer.adapter.send(send()).await.unwrap();
    assert_eq!(first.outcome, SendOutcome::Accepted);
    assert!(!first.replayed);
    adapter.index_cycle(&adapter.index).await.unwrap();
    assert!(search_view(&fixture, FolderRole::Sent).await.is_empty());

    let replay = peer.adapter.send(send()).await.unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.outcome, SendOutcome::Accepted);
    let commands = peer.task.await.unwrap();
    assert_eq!(commands.iter().filter(|cmd| *cmd == "DATA").count(), 1);
    fixture.publish_view();
    adapter.index_cycle(&adapter.index).await.unwrap();
    let sent = search_view(&fixture, FolderRole::Sent).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].subject.as_deref(), Some("Facture é"));
}

#[tokio::test]
async fn delayed_starred_membership_catches_up_to_live_flag() {
    let peer = TestPeer::new(
        vec![
            select("SELECT \"INBOX\""),
            flags(1, "\\Seen"),
            ok("UID STORE 1 +FLAGS.SILENT (\\Flagged)"),
        ],
        false,
        permissions(),
    )
    .await;
    let result = peer
        .adapter
        .set_starred(StarredInput {
            message_ref: peer.reference("INBOX", 1),
            starred: true,
        })
        .await
        .unwrap();
    assert_eq!(result.outcome, "applied");
    peer.task.await.unwrap();
    let fixture = tests::Fixture::delayed_view(&peer.adapter, "Starred").await;
    let adapter = &fixture.adapter;
    adapter.index_cycle(&adapter.index).await.unwrap();
    let inbox = search_view(&fixture, FolderRole::Inbox).await;
    assert_eq!(inbox[0].message_ref, result.message_ref);
    assert!(inbox[0].starred);
    assert!(search_view(&fixture, FolderRole::Starred).await.is_empty());

    fixture.publish_view();
    adapter.index_cycle(&adapter.index).await.unwrap();
    let starred = search_view(&fixture, FolderRole::Starred).await;
    assert_eq!(starred.len(), 1);
    assert!(starred[0].starred);
    assert_eq!(starred[0].subject, inbox[0].subject);
}

#[tokio::test]
async fn smtp_acceptance_and_recipient_rejection_are_durable() {
    for reject in [false, true] {
        let steps = submission_steps(reject);
        let peer = TestPeer::new(
            steps,
            true,
            WriteConfig {
                sends_per_minute: 1,
                permissions: Permissions {
                    send: true,
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await;
        let send = || SendInput {
            idempotency_key: "synthetic-send-key-0002".into(),
            content: content(),
        };
        let expected = if reject {
            SendOutcome::Rejected
        } else {
            SendOutcome::Accepted
        };
        assert_eq!(peer.adapter.send(send()).await.unwrap().outcome, expected);
        assert_eq!(
            peer.adapter.refresh.pop().as_deref(),
            (!reject).then_some("Sent")
        );
        assert!(peer.adapter.send(send()).await.unwrap().replayed);
        assert!(peer.adapter.refresh.pop().is_none());
        let mut next = send();
        next.idempotency_key = "synthetic-other-send-key".into();
        assert_eq!(
            peer.adapter.send(next).await.unwrap_err(),
            MailError::RateLimited
        );
        let commands = peer.task.await.unwrap();
        assert_eq!(commands.iter().any(|c| c == "DATA"), !reject);
    }
}
#[tokio::test]
async fn smtp_pin_name_failure_sends_no_credentials() {
    let mut peer = TestPeer::new(
        vec![],
        true,
        WriteConfig {
            permissions: Permissions {
                send: true,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await;
    peer.adapter.config.tls_server_name = "wrong.example.org".into();
    let result = peer
        .adapter
        .send(SendInput {
            idempotency_key: "synthetic-send-key-0003".into(),
            content: content(),
        })
        .await
        .unwrap();
    assert_eq!(result.outcome, SendOutcome::Rejected);
    assert!(peer.task.await.unwrap().is_empty());
}
#[tokio::test]
async fn confirmed_replacement_survives_retirement_failure() {
    let old = compose::encode(&content(), "me@example.org", "old", true);
    let mut updated = content();
    updated.body = "Changed body".into();
    let new = compose::encode(&updated, "me@example.org", "new", true);
    let peer = TestPeer::new(
        vec![
            caps(),
            folders(),
            select("EXAMINE \"Drafts\""),
            draft_fetch(1, &old, true),
            append(2),
            select("EXAMINE \"Drafts\""),
            draft_fetch(2, &new, true),
            select("EXAMINE \"Drafts\""),
            draft_fetch(1, &old, true),
            select("SELECT \"Drafts\""),
            flags(1, "\\Draft \\Seen"),
            step("UID MOVE 1 \"Trash\"", "{tag} NO failed\r\n"),
        ],
        false,
        permissions(),
    )
    .await;
    let reference = peer.reference("Drafts", 1);
    let revision = crate::mail::receipts::digest(&[7; 32], "owner", &reference, &old);
    let result = peer
        .adapter
        .update_draft(UpdateDraftInput {
            message_ref: reference.clone(),
            expected_revision: revision,
            patch: DraftPatch {
                body: Some(updated.body),
                ..Default::default()
            },
        })
        .await
        .unwrap();
    assert_eq!(result.outcome, "partial");
    assert_eq!(result.previous_message_ref, Some(reference));
    assert_eq!(
        peer.adapter
            .references
            .message(&result.message_ref)
            .unwrap()
            .2,
        2
    );
    peer.task.await.unwrap();
}

#[tokio::test]
async fn read_state_changes_only_seen_and_stale_generation_prevents_store() {
    let peer = TestPeer::new(
        vec![
            select("SELECT \"INBOX\""),
            flags(1, "\\Seen \\Flagged"),
            ok("UID STORE 1 -FLAGS.SILENT (\\Seen)"),
        ],
        false,
        permissions(),
    )
    .await;
    assert_eq!(
        peer.adapter
            .set_read_state(ReadStateInput {
                message_ref: peer.reference("INBOX", 1),
                read: false
            })
            .await
            .unwrap()
            .outcome,
        "applied"
    );
    peer.task.await.unwrap();
    let peer = TestPeer::new(vec![select("SELECT \"INBOX\"")], false, permissions()).await;
    let stale = peer.adapter.references.sign(Reference::Message {
        folder: "INBOX".into(),
        generation: 6,
        uid: 1,
    });
    assert_eq!(
        peer.adapter
            .set_starred(StarredInput {
                message_ref: stale,
                starred: true
            })
            .await
            .unwrap_err(),
        MailError::StaleReference
    );
    peer.task.await.unwrap();
}

#[tokio::test]
async fn waiting_for_write_capacity_is_included_in_deadline() {
    let mut peer = TestPeer::new(vec![], false, permissions()).await;
    peer.adapter.limits.deadline = Duration::from_millis(20);
    peer.adapter.limits.semaphore = Arc::new(tokio::sync::Semaphore::new(1));
    let _held = peer.adapter.limits.semaphore.acquire().await.unwrap();
    assert_eq!(
        peer.adapter
            .set_starred(StarredInput {
                message_ref: peer.reference("INBOX", 1),
                starred: true
            })
            .await
            .unwrap_err(),
        MailError::OutcomeUnknown
    );
    peer.task.abort();
}

#[tokio::test]
async fn receipt_persistence_failure_prevents_smtp_access() {
    let peer = TestPeer::new(
        vec![],
        true,
        WriteConfig {
            permissions: Permissions {
                send: true,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await;
    // Block creation of the rollback journal before the reservation commits.
    let path = peer._dir.path().join("state/state.db-journal");
    std::fs::create_dir(&path).unwrap();
    let result = peer
        .adapter
        .send(SendInput {
            idempotency_key: "synthetic-persistence-key".into(),
            content: content(),
        })
        .await;
    assert_eq!(result.unwrap_err(), MailError::ReceiptUnavailable);
    assert!(!peer.task.is_finished());
    peer.task.abort();
}

#[tokio::test]
async fn created_drafts_with_literal_replacement_characters_are_verified() {
    let mut value = content();
    value.subject = "A literal � in the subject".into();
    value.body = "A literal � in the body".into();
    let raw = compose::encode(&value, "me@example.org", "synthetic", true);
    let peer = TestPeer::new(
        vec![
            caps(),
            folders(),
            append(2),
            select("EXAMINE \"Drafts\""),
            draft_fetch(2, &raw, true),
        ],
        false,
        permissions(),
    )
    .await;
    let result = peer.adapter.create_draft(value).await.unwrap();
    assert_eq!(result.outcome, "applied");
    assert!(result.revision.is_some());
    assert!(
        peer.task
            .await
            .unwrap()
            .iter()
            .any(|c| c.starts_with("APPEND"))
    );
}

#[tokio::test]
async fn flag_changes_preserve_text_and_unrelated_search_snapshots() {
    for starred in [false, true] {
        let peer = TestPeer::new(
            vec![
                select("SELECT \"INBOX\""),
                flags(1, ""),
                ok(if starred {
                    "UID STORE 1 +FLAGS.SILENT (\\Flagged)"
                } else {
                    "UID STORE 1 +FLAGS.SILENT (\\Seen)"
                }),
            ],
            false,
            permissions(),
        )
        .await;
        let index = peer.adapter.index.clone();
        let mut snapshots = Vec::new();
        for folder in ["INBOX", "Starred"] {
            index.prepare_folder(folder.into(), 7, 1, 1).await.unwrap();
            index
                .put(
                    folder.into(),
                    7,
                    crate::index::Document {
                        uid: 1,
                        received_at: None,
                        subject: "synthetic".into(),
                        sender: "me@example.org".into(),
                        recipients: String::new(),
                        body: "marker".into(),
                        truncated: false,
                        has_attachments: false,
                    },
                )
                .await
                .unwrap();
            snapshots.push(
                index
                    .snapshot(&crate::index::Search::test(folder, 7, "filter", "marker"))
                    .await
                    .unwrap(),
            );
        }
        let reference = peer.reference("INBOX", 1);
        if starred {
            peer.adapter
                .set_starred(StarredInput {
                    message_ref: reference,
                    starred: true,
                })
                .await
                .unwrap();
        } else {
            peer.adapter
                .set_read_state(ReadStateInput {
                    message_ref: reference,
                    read: true,
                })
                .await
                .unwrap();
        }
        let search = crate::index::Search::test("INBOX", 7, "filter", "marker");
        let inbox = index.page(&search, snapshots[0], None, 10).await.unwrap();
        assert_eq!(inbox.coverage.indexed, 1);
        assert_eq!(
            index
                .snippets(&search, vec![inbox.items[0].uid])
                .await
                .unwrap()[0]
                .as_deref(),
            Some("marker")
        );
        let star = index
            .page(
                &crate::index::Search::test("Starred", 7, "filter", "marker"),
                snapshots[1],
                None,
                10,
            )
            .await;
        assert_eq!(star.unwrap().coverage.indexed, 1);
        peer.task.await.unwrap();
    }
}

#[tokio::test]
async fn stalled_smtp_allows_receipt_replays_and_independent_submissions() {
    let mut config = permissions();
    config.permissions.send = true;
    let mut peer = TestPeer::new(vec![], true, config).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    Arc::get_mut(peer.adapter.writes.as_mut().unwrap())
        .unwrap()
        .config
        .smtp_address = listener.local_addr().unwrap().to_string();
    let input = |key: &str| SendInput {
        idempotency_key: key.into(),
        content: content(),
    };
    let completed = "synthetic-completed-key";
    {
        let w = peer.adapter.writes.as_ref().unwrap();
        let digest = crate::mail::receipts::digest(
            &w.key,
            &w.owner,
            &w.config.sender,
            &serde_json::to_vec(&content()).unwrap(),
        );
        w.receipts
            .as_ref()
            .unwrap()
            .run(move |store| {
                store.begin(completed, &digest)?;
                store.finish(completed, SendOutcome::Accepted)
            })
            .await
            .unwrap();
    }
    let submit = || {
        let adapter = peer.adapter.clone();
        tokio::spawn(async move {
            adapter
                .send(SendInput {
                    idempotency_key: "synthetic-stalled-key".into(),
                    content: content(),
                })
                .await
        })
    };
    // Both requests start together; exactly one may reserve the key and connect.
    let mut first = submit();
    let mut second = submit();
    let (_socket, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let (first_finished, duplicate) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::select! {
            result = &mut first => (true, result.unwrap().unwrap()),
            result = &mut second => (false, result.unwrap().unwrap()),
        }
    })
    .await
    .unwrap();
    assert!(duplicate.replayed);
    assert_eq!(duplicate.outcome, SendOutcome::Unknown);
    let slow = if first_finished { second } else { first };
    let replay = tokio::time::timeout(
        Duration::from_millis(200),
        peer.adapter.send(input(completed)),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(replay.outcome, SendOutcome::Accepted);
    assert!(replay.replayed);
    let pending = peer
        .adapter
        .send(input("synthetic-stalled-key"))
        .await
        .unwrap();
    assert_eq!(pending.outcome, SendOutcome::Unknown);
    assert!(pending.replayed);
    let mut conflicting = input("synthetic-stalled-key");
    conflicting.content.subject = "Different synthetic content".into();
    assert_eq!(
        peer.adapter.send(conflicting).await.unwrap_err(),
        MailError::ReceiptConflict
    );
    let other = tokio::spawn({
        let adapter = peer.adapter.clone();
        async move {
            adapter
                .send(SendInput {
                    idempotency_key: "synthetic-second-key".into(),
                    content: content(),
                })
                .await
        }
    });
    let (_other_socket, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
        .await
        .unwrap()
        .unwrap();
    slow.abort();
    other.abort();
    let _ = slow.await;
    let _ = other.await;
    assert_eq!(
        peer.adapter
            .send(input("synthetic-stalled-key"))
            .await
            .unwrap()
            .outcome,
        SendOutcome::Unknown
    );
    peer.task.abort();
}
