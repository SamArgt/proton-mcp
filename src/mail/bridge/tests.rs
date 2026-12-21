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
    inbox_only: AtomicBool,
    delayed_folder: Mutex<Option<&'static str>>,
    visible: AtomicBool,
    generation: AtomicU32,
    rotate_after_structure: AtomicBool,
    next_uid: AtomicU32,
    vanish: AtomicU32,
    vanish_on_fetch: AtomicU32,
    unread_through: AtomicU32,
    delay: AtomicBool,
    fetch_started: AtomicUsize,
    active: AtomicUsize,
    attachment: Mutex<Option<TestAttachment>>,
    internal_dates: Mutex<std::collections::BTreeMap<u32, Option<&'static str>>>,
    html: Mutex<Option<String>>,
}

#[derive(Clone)]
struct TestAttachment {
    structure: String,
    headers: String,
    body: String,
}
pub(crate) struct Fixture {
    pub(crate) adapter: MailAdapter,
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
    pub(crate) async fn new() -> Self {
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
            crate::index::Index::for_test(dir.path(), "test-owner").await,
        )
        .unwrap();
        let state = Arc::new(State {
            commands: Mutex::new(Vec::new()),
            inbox_only: AtomicBool::new(false),
            delayed_folder: Mutex::default(),
            visible: AtomicBool::new(false),
            generation: AtomicU32::new(7),
            rotate_after_structure: AtomicBool::new(false),
            next_uid: AtomicU32::new(43),
            vanish: AtomicU32::new(0),
            vanish_on_fetch: AtomicU32::new(0),
            unread_through: AtomicU32::new(u32::MAX),
            delay: AtomicBool::new(false),
            fetch_started: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
            attachment: Mutex::new(None),
            internal_dates: Mutex::default(),
            html: Mutex::default(),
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
    pub(super) async fn delayed_view(writer: &MailAdapter, folder: &'static str) -> Self {
        let mut fixture = Self::new().await;
        // The scripted write peer handles one submission. Use its index, queue
        // and references with the multi-session read peer for reconciliation.
        fixture.adapter.index = writer.index.clone();
        fixture.adapter.refresh = writer.refresh.clone();
        fixture.adapter.references = writer.references.clone();
        fixture.adapter.write_gate = writer.write_gate.clone();
        *fixture.state.delayed_folder.lock().unwrap() = Some(folder);
        fixture.set_boundary(7, 2);
        if folder == "Starred" {
            fixture.state.unread_through.store(0, Ordering::SeqCst);
        }
        fixture
    }

    pub(super) fn publish_view(&self) {
        self.state.visible.store(true, Ordering::SeqCst);
    }

    pub(crate) fn set_boundary(&self, generation: u32, next: u32) {
        self.state.generation.store(generation, Ordering::SeqCst);
        self.state.next_uid.store(next, Ordering::SeqCst);
    }
    pub(crate) fn commands(&self) -> Vec<String> {
        self.state.commands.lock().unwrap().clone()
    }
    fn set_attachment(&self, mime: &str, encoding: &str, body: &str) {
        let (ty, sub) = mime.split_once('/').unwrap();
        let structure = STRUCTURE
            .replace("\"APPLICATION\" \"PDF\"", &format!("\"{ty}\" \"{sub}\""))
            .replace(
                "\"BASE64\" 100000000",
                &format!(
                    "\"{encoding}\" {}{}",
                    body.len(),
                    if ty == "text" { " 1" } else { "" }
                ),
            );
        *self.state.attachment.lock().unwrap() = Some(TestAttachment {
            structure,
            headers: format!(
                "Content-Type: {mime}; charset=utf-8\r\nContent-Transfer-Encoding: {encoding}\r\nContent-Disposition: attachment; filename=sample\r\n\r\n"
            ),
            body: body.into(),
        });
    }
    async fn part_ref(&self) -> String {
        self.adapter
            .list_attachments(MessageInput {
                message_ref: self.reference().await,
            })
            .await
            .unwrap()
            .attachments
            .remove(0)
            .part_ref
    }
    async fn reference(&self) -> String {
        self.adapter.references.sign(Reference::Message {
            folder: "INBOX".into(),
            generation: 7,
            uid: 42,
        })
    }
    fn uid(&self, message: &SearchMessage) -> u32 {
        self.adapter
            .references
            .message(&message.message_ref)
            .unwrap()
            .2
    }
    async fn seed(&self, folder: &str, count: u32) {
        self.seed_with_files(folder, count, &[]).await;
    }
    async fn seed_with_files(&self, folder: &str, count: u32, files: &[u32]) {
        let index = &self.adapter.index;
        index
            .prepare_folder(folder.into(), 7, count, count)
            .await
            .unwrap();
        for uid in 1..=count {
            index
                .put(
                    folder.into(),
                    7,
                    crate::index::Document {
                        uid,
                        received_at: Some(1796030100),
                        subject: "Facture é".into(),
                        sender: "robot@example.org".into(),
                        recipients: String::new(),
                        body: "Bonjour é".into(),
                        truncated: false,
                        has_attachments: files.contains(&uid),
                    },
                )
                .await
                .unwrap();
        }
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
    let mut hidden = false;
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
            if let Some(folder) = *state.delayed_folder.lock().unwrap() {
                output.push_str(&format!(
                    "* LIST () \"/\" \"INBOX\"\r\n* LIST () \"/\" \"{folder}\"\r\n"
                ));
            } else if state.inbox_only.load(Ordering::SeqCst) {
                output.push_str("* LIST () \"/\" \"INBOX\"\r\n");
            } else {
                output.push_str("* LIST (\\Noselect) \"/\" \"Folders\"\r\n* LIST () \"/\" \"INBOX\"\r\n* LIST () \"/\" \"Folders/Caf&AOk-\"\r\n");
            }
        } else if command.starts_with("EXAMINE ") {
            hidden = state
                .delayed_folder
                .lock()
                .unwrap()
                .is_some_and(|folder| command.contains(folder))
                && !state.visible.load(Ordering::SeqCst);
            let next = if hidden {
                1
            } else {
                state.next_uid.load(Ordering::SeqCst)
            };
            output.push_str(&format!(
                "* {} EXISTS\r\n* OK [UIDVALIDITY {}] generation\r\n* OK [UIDNEXT {}] next\r\n",
                next.saturating_sub(1),
                state.generation.load(Ordering::SeqCst),
                next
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
            if !hidden && !command.contains("no-match") {
                let mut last = state.next_uid.load(Ordering::SeqCst).saturating_sub(1);
                if command.contains("UNSEEN") {
                    last = last.min(state.unread_through.load(Ordering::SeqCst));
                }
                for uid in 1..=last {
                    if ranges.iter().any(|(low, high)| uid >= *low && uid <= *high)
                        && uid != state.vanish.load(Ordering::SeqCst)
                    {
                        output.push_str(&format!(" {uid}"));
                    }
                }
            }
            output.push_str("\r\n");
        } else if let Some(rest) = command.strip_prefix("UID FETCH ") {
            let metadata = command.ends_with("(UID INTERNALDATE)");
            if !metadata {
                state.fetch_started.fetch_add(1, Ordering::SeqCst);
            }
            if !metadata && state.delay.load(Ordering::SeqCst) {
                // Wait for the client to close while the response is outstanding.
                let mut pending = String::new();
                let _ = stream.read_line(&mut pending).await;
                return Ok(());
            }
            let (uids, query) = rest.split_once(' ').unwrap();
            let requested: Vec<u32> = if let Some((low, high)) = uids.split_once(':') {
                (low.parse::<u32>().unwrap()..=high.parse::<u32>().unwrap().min(42)).collect()
            } else {
                uids.split(',').rev().map(|s| s.parse().unwrap()).collect()
            };
            for uid in requested {
                if uid == state.vanish.load(Ordering::SeqCst)
                    || uid == state.vanish_on_fetch.load(Ordering::SeqCst)
                {
                    continue;
                }
                output.push_str(&format!("* 1 FETCH (UID {uid}"));
                let html = state.html.lock().unwrap();
                if let Some(body) = &*html {
                    if query.contains("BODYSTRUCTURE") {
                        output.push_str(&format!(
                            " BODYSTRUCTURE (\"TEXT\" \"HTML\" NIL NIL NIL \"8BIT\" {} 1)",
                            body.len()
                        ));
                    }
                    if query.contains("BODY.PEEK[1.MIME]") {
                        literal(
                            &mut output,
                            "1.MIME",
                            "Content-Type: text/html; charset=utf-8\r\n\r\n",
                        );
                    }
                    if query.contains("BODY.PEEK[1]") {
                        literal(&mut output, "1", body);
                    }
                } else if query.contains("BODYSTRUCTURE") {
                    let attachment = state.attachment.lock().unwrap();
                    let structure = attachment
                        .as_ref()
                        .map(|a| a.structure.as_str())
                        .unwrap_or(STRUCTURE);
                    output.push_str(&format!(" BODYSTRUCTURE {structure}"));
                    if state.rotate_after_structure.swap(false, Ordering::SeqCst) {
                        state.generation.fetch_add(1, Ordering::SeqCst);
                    }
                }
                if query.contains("FLAGS") {
                    output.push_str(if uid > state.unread_through.load(Ordering::SeqCst) {
                        " FLAGS (\\Seen \\Flagged)"
                    } else {
                        " FLAGS ()"
                    });
                }
                if query.contains("INTERNALDATE")
                    && let Some(date) = state
                        .internal_dates
                        .lock()
                        .unwrap()
                        .get(&uid)
                        .copied()
                        .unwrap_or(Some("30-Nov-2026 09:15:00 +0000"))
                {
                    output.push_str(&format!(" INTERNALDATE \"{date}\""));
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
                    let attachment = state.attachment.lock().unwrap();
                    literal(
                        &mut output,
                        "2.MIME",
                        attachment
                            .as_ref()
                            .map(|a| a.headers.as_str())
                            .unwrap_or(PDF_MIME),
                    );
                }
                if query.contains("BODY.PEEK[2]") {
                    let attachment = state.attachment.lock().unwrap();
                    let attachment = attachment
                        .as_ref()
                        .expect("metadata lookup requested attachment payload");
                    literal(&mut output, "2", &attachment.body);
                }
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
    fixture.seed("INBOX", 42).await;
    fixture.state.vanish.store(42, Ordering::SeqCst);
    let page = fixture
        .adapter
        .search(SearchInput {
            limit: Some(2),
            ..Default::default()
        })
        .await
        .unwrap();
    let uids: Vec<_> = page.messages.iter().map(|m| fixture.uid(m)).collect();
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
    let uids: Vec<_> = page.messages.iter().map(|m| fixture.uid(m)).collect();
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
async fn dense_search_defaults_to_ten_and_accepts_explicit_limits_on_continuation() {
    let fixture = Fixture::new().await;
    fixture.seed("INBOX", 42).await;
    let mut cursor = None;
    let mut uids = Vec::new();
    for (limit, expected) in [(None, 10), (Some(20), 20), (Some(50), 12)] {
        let page = fixture
            .adapter
            .search(SearchInput {
                limit,
                cursor,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(page.messages.len(), expected);
        uids.extend(page.messages.iter().map(|m| fixture.uid(m)));
        cursor = page.next_cursor;
    }
    assert!(cursor.is_none());
    assert_eq!(uids, (1..=42).rev().collect::<Vec<_>>());
    assert_eq!(
        fixture
            .commands()
            .iter()
            .filter(|c| c.starts_with("UID SEARCH "))
            .count(),
        3
    );
}

#[tokio::test]
async fn sparse_unread_search_reaches_matches_after_four_empty_windows() {
    let fixture = Fixture::new().await;
    fixture.set_boundary(7, 2061);
    fixture.seed("INBOX", 2060).await;
    fixture.state.unread_through.store(12, Ordering::SeqCst);
    let input = SearchInput {
        unread: Some(true),
        ..Default::default()
    };
    let page = fixture.adapter.search(input.clone()).await.unwrap();
    let uid = |m: &SearchMessage| fixture.uid(m);
    assert_eq!(
        page.messages.iter().map(uid).collect::<Vec<_>>(),
        (3..=12).rev().collect::<Vec<_>>()
    );
    let commands = fixture.commands();
    assert_eq!(
        commands
            .iter()
            .filter(|c| c.starts_with("UID SEARCH ") && c.ends_with(" UNSEEN"))
            .count(),
        5
    );
    assert_eq!(
        commands
            .iter()
            .filter(|c| c.starts_with("UID FETCH "))
            .count(),
        1
    );
    let last = fixture
        .adapter
        .search(SearchInput {
            cursor: page.next_cursor,
            ..input
        })
        .await
        .unwrap();
    assert_eq!(last.messages.iter().map(uid).collect::<Vec<_>>(), [2, 1]);
    assert!(last.next_cursor.is_none());
}

#[tokio::test]
async fn filtered_text_search_resumes_after_budget_and_refills_after_vanished_fetch() {
    let mut fixture = Fixture::new().await;
    fixture.adapter.limits.settings.text_scan_range = 4;
    fixture.seed("INBOX", 42).await;
    fixture.state.unread_through.store(6, Ordering::SeqCst);
    fixture.state.vanish_on_fetch.store(5, Ordering::SeqCst);
    for sort in [SearchSort::Relevance, SearchSort::ReceivedDesc] {
        let input = SearchInput {
            query: Some("bonjour".into()),
            unread: Some(true),
            sort: Some(sort),
            limit: Some(2),
            ..Default::default()
        };
        let empty = fixture.adapter.search(input.clone()).await.unwrap();
        assert!(empty.messages.is_empty());
        assert!(empty.next_cursor.is_some());
        // UIDs 10..7 still fail the filter. UID 5 disappears after SEARCH.
        let mut cursor = empty.next_cursor;
        let mut uids = Vec::new();
        for expected in [2, 2, 1] {
            let page = fixture
                .adapter
                .search(SearchInput {
                    cursor,
                    ..input.clone()
                })
                .await
                .unwrap();
            assert_eq!(page.messages.len(), expected);
            for message in page.messages {
                assert_eq!(message.snippet.as_deref(), Some("Bonjour é"));
                uids.push(fixture.uid(&message));
            }
            cursor = page.next_cursor;
        }
        assert_eq!(uids, [6, 4, 3, 2, 1]);
        assert!(cursor.is_none());
    }
}

#[tokio::test]
async fn full_page_with_only_removed_candidates_left_needs_no_cursor() {
    let fixture = Fixture::new().await;
    fixture.seed("INBOX", 11).await;
    fixture.state.vanish.store(1, Ordering::SeqCst);
    let page = fixture
        .adapter
        .search(SearchInput::default())
        .await
        .unwrap();
    assert_eq!(page.messages.len(), 10);
    assert!(page.next_cursor.is_none());
}

#[tokio::test]
async fn filtered_headers_use_cached_candidates_and_recheck_live_addresses() {
    let fixture = Fixture::new().await;
    fixture.seed("INBOX", 4).await;
    let index = &fixture.adapter.index;
    // The failed row must reach live validation even without indexed headers.
    index
        .failed("INBOX".into(), 7, 4, Some(1796030100))
        .await
        .unwrap();
    let page = fixture
        .adapter
        .search(SearchInput {
            sender: Some("example.net".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(page.messages.is_empty());
    let commands = fixture.commands();
    let searches = commands
        .iter()
        .filter(|c| c.starts_with("UID SEARCH"))
        .collect::<Vec<_>>();
    assert_eq!(searches.len(), 1);
    assert!(searches[0].contains(" UID 4 ALL"));
    assert!(commands.iter().any(|c| c.starts_with("UID FETCH 4 ")));

    for query in [None, Some("bonjour".into())] {
        let input = SearchInput {
            sender: Some("EXAMPLE.ORG".into()),
            subject: Some("TURE É".into()),
            limit: Some(2),
            query: query.clone(),
            ..Default::default()
        };
        let page = fixture.adapter.search(input.clone()).await.unwrap();
        let next = fixture
            .adapter
            .search(SearchInput {
                cursor: Some(page.next_cursor.unwrap()),
                ..input
            })
            .await
            .unwrap();
        let ids = page
            .messages
            .iter()
            .chain(&next.messages)
            .map(|m| fixture.uid(m))
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            if query.is_some() {
                vec![3, 2, 1]
            } else {
                vec![4, 3, 2, 1]
            }
        );
    }
}

#[tokio::test]
async fn empty_bounded_search_has_a_continuation() {
    let mut fixture = Fixture::new().await;
    fixture.adapter.limits.settings.scan_range = 2;
    fixture.seed("INBOX", 17).await;
    let input = SearchInput {
        subject: Some("no-match".into()),
        ..Default::default()
    };
    let first = fixture.adapter.search(input.clone()).await.unwrap();
    assert!(first.messages.is_empty());
    assert!(first.next_cursor.is_some());
    let last = fixture
        .adapter
        .search(SearchInput {
            cursor: first.next_cursor,
            ..input
        })
        .await
        .unwrap();
    assert!(last.messages.is_empty());
    assert!(last.next_cursor.is_none());
    assert!(
        fixture
            .commands()
            .iter()
            .all(|c| !c.starts_with("UID FETCH") && !c.starts_with("UID SEARCH"))
    );
}

#[tokio::test]
async fn references_bind_folder_and_reject_generation_change_and_missing_uid() {
    let fixture = Fixture::new().await;
    fixture.seed("Folders/Caf&AOk-", 42).await;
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
    let (query, _) = search_filters(&SearchInput {
        recipient: Some("person@example.org".into()),
        unread: Some(true),
        ..Default::default()
    })
    .unwrap();
    assert!(query.contains("OR TO") && query.contains("CC") && query.contains("UNSEEN"));
}

#[tokio::test]
async fn search_role_requires_a_selectable_system_folder() {
    let fixture = Fixture::new().await;
    fixture.state.inbox_only.store(true, Ordering::SeqCst);
    let adapter = &fixture.adapter;
    adapter.index_cycle(&adapter.index).await.unwrap();
    let inbox = adapter
        .search(SearchInput {
            folder_role: Some(FolderRole::Inbox),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!inbox.messages.is_empty());
    assert!(matches!(
        adapter
            .search(SearchInput {
                folder_role: Some(FolderRole::Sent),
                ..Default::default()
            })
            .await,
        Err(MailError::InvalidField("folder_role", _))
    ));
}

#[tokio::test]
async fn received_order_beats_uid_order_across_pages_and_rejects_sort_changes() {
    let fixture = Fixture::new().await;
    fixture.state.inbox_only.store(true, Ordering::SeqCst);
    fixture.set_boundary(7, 5);
    // Same instant with different offsets, followed by March and an unknown date.
    fixture.state.internal_dates.lock().unwrap().extend([
        (1, Some("10-Dec-2026 10:00:00 +0000")),
        (2, Some("10-Dec-2026 11:00:00 +0100")),
        (3, None),
        (4, Some("09-Mar-2026 10:00:00 +0000")),
    ]);
    let adapter = &fixture.adapter;
    adapter.index_cycle(&adapter.index).await.unwrap();
    let uid = |m: &SearchMessage| adapter.references.message(&m.message_ref).unwrap().2;
    let input = SearchInput {
        limit: Some(1),
        unread: Some(true),
        ..Default::default()
    };
    let first = adapter.search(input.clone()).await.unwrap();
    assert_eq!(first.sort, SearchSort::ReceivedDesc);
    assert_eq!(first.index.pending, 0);
    assert!(first.messages[0].snippet.is_none());
    assert_eq!(uid(&first.messages[0]), 2);
    fixture.set_boundary(7, 6);
    let stale = adapter.search(input.clone()).await.unwrap();
    assert_eq!(stale.index.pending, 1);
    assert_eq!(stale.index.state, "indexing");
    adapter.index_cycle(&adapter.index).await.unwrap();
    let mut ids = vec![2];
    let mut cursor = first.next_cursor;
    while let Some(value) = cursor {
        let next = adapter
            .search(SearchInput {
                cursor: Some(value),
                ..input.clone()
            })
            .await
            .unwrap();
        ids.extend(next.messages.iter().map(uid));
        cursor = next.next_cursor;
    }
    assert_eq!(ids, [2, 1, 4, 3]);
    let query = SearchInput {
        query: Some("bonjour".into()),
        ..input
    };
    let text = adapter.search(query.clone()).await.unwrap();
    assert_eq!(text.sort, SearchSort::Relevance);
    assert_eq!(uid(&text.messages[0]), 2);
    let commands = fixture.commands().len();
    assert_eq!(
        adapter
            .search(SearchInput {
                cursor: text.next_cursor,
                sort: Some(SearchSort::ReceivedDesc),
                ..query.clone()
            })
            .await
            .unwrap_err(),
        MailError::InvalidReference
    );
    assert!(matches!(
        adapter
            .search(SearchInput {
                sort: Some(SearchSort::Relevance),
                ..Default::default()
            })
            .await,
        Err(MailError::InvalidField("sort", _))
    ));
    assert_eq!(fixture.commands().len(), commands);
    let by_date = adapter
        .search(SearchInput {
            sort: Some(SearchSort::ReceivedDesc),
            limit: Some(10),
            ..query
        })
        .await
        .unwrap();
    assert_eq!(by_date.sort, SearchSort::ReceivedDesc);
    assert_eq!(
        by_date.messages.iter().map(uid).collect::<Vec<_>>(),
        [2, 1, 5, 4, 3]
    );
    assert!(
        fixture
            .commands()
            .iter()
            .any(|c| c.starts_with("UID SEARCH") && c.contains("UNSEEN"))
    );
}

#[tokio::test]
async fn html_padding_does_not_consume_read_or_index_budget_and_late_matches_get_context() {
    let mut fixture = Fixture::new().await;
    fixture.state.inbox_only.store(true, Ordering::SeqCst);
    fixture.set_boundary(7, 2);
    let padding = "\u{200c}\u{a0}".repeat(15000);
    let html = format!(
        "<p>{padding}Welcome {}</p><p>Votre facture spéciale arrive demain.</p>",
        "intro ".repeat(120)
    );
    *fixture.state.html.lock().unwrap() = Some(html);
    Arc::get_mut(&mut fixture.adapter.index)
        .unwrap()
        .config
        .output_bytes = 1024;
    let adapter = &fixture.adapter;
    adapter.index_cycle(&adapter.index).await.unwrap();
    let mut result = adapter
        .search(SearchInput {
            query: Some("speciale".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(result.index.truncated, 0);
    let hit = result.messages.remove(0);
    let snippet = hit.snippet.unwrap();
    assert!(
        snippet.contains("facture spéciale arrive")
            && snippet.len() <= 512
            && !snippet.contains("Welcome")
    );
    let message = adapter
        .read(MessageInput {
            message_ref: hit.message_ref,
        })
        .await
        .unwrap();
    assert!(
        message.text.contains("Welcome") && message.text.contains("spéciale") && !message.truncated
    );
    assert!(message.text.len() < 1024);
}

#[tokio::test]
async fn attachment_filter_skips_unknowns_and_binds_continuations() {
    let mut fixture = Fixture::new().await;
    fixture.set_boundary(7, 6);
    fixture.seed_with_files("INBOX", 5, &[2, 4]).await;
    fixture
        .adapter
        .index
        .incomplete(
            "INBOX".into(),
            7,
            5,
            None,
            Some(Envelope {
                subject: Some("Facture".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
    let all = fixture
        .adapter
        .search(SearchInput::default())
        .await
        .unwrap();
    assert_eq!(all.messages.len(), 5);
    assert_eq!(all.messages[0].has_attachments, None);
    assert_eq!(all.attachment_unknown_skipped, None);

    fixture.adapter.limits.settings.search_rounds = 1;
    for query in [None, Some("facture".into())] {
        for (required, expected) in [(true, vec![4, 2]), (false, vec![3, 1])] {
            let input = SearchInput {
                query: query.clone(),
                has_attachments: Some(required),
                sort: Some(SearchSort::ReceivedDesc),
                limit: Some(1),
                ..Default::default()
            };
            let first = fixture.adapter.search(input.clone()).await.unwrap();
            assert!(first.messages.is_empty());
            assert_eq!(first.attachment_unknown_skipped, Some(1));
            let mut cursor = first.next_cursor;
            assert!(cursor.is_some());
            for changed in [None, Some(!required)] {
                assert!(matches!(
                    fixture
                        .adapter
                        .search(SearchInput {
                            cursor: cursor.clone(),
                            has_attachments: changed,
                            ..input.clone()
                        })
                        .await,
                    Err(MailError::InvalidReference)
                ));
            }
            let mut seen = Vec::new();
            for _ in 0..4 {
                let page = fixture
                    .adapter
                    .search(SearchInput {
                        cursor: Some(cursor.take().unwrap()),
                        ..input.clone()
                    })
                    .await
                    .unwrap();
                assert_eq!(page.attachment_unknown_skipped, None);
                for hit in page.messages {
                    assert_eq!(hit.has_attachments, Some(required));
                    seen.push(fixture.uid(&hit));
                }
                cursor = page.next_cursor;
            }
            assert!(cursor.is_none());
            assert_eq!(seen, expected);
        }
    }
    assert!(
        fixture
            .commands()
            .iter()
            .filter(|cmd| cmd.starts_with("UID FETCH"))
            .all(|cmd| cmd.contains("BODY.PEEK[HEADER]") && !cmd.contains("BODYSTRUCTURE"))
    );
}

#[tokio::test]
async fn indexed_search_decodes_mime_resumes_and_validates_live_mail() {
    let mut fixture = Fixture::new().await;
    fixture.state.next_uid.store(5, Ordering::SeqCst);
    let config = crate::index::IndexConfig {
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
    fixture.adapter.index = index.clone();
    fixture.adapter.index_cycle(&index).await.unwrap();
    let input = SearchInput {
        query: Some("bonjour".into()),
        limit: Some(1),
        ..Default::default()
    };
    fixture.state.unread_through.store(3, Ordering::SeqCst);
    let first = fixture.adapter.search(input.clone()).await.unwrap();
    assert_eq!(first.messages.len(), 1);
    assert_eq!(first.messages[0].snippet.as_deref(), Some("Bonjour é"));
    let detail = serde_json::to_value(&first.messages[0]).unwrap();
    assert_eq!(detail["unread"], false);
    assert_eq!(detail["starred"], true);
    assert_eq!(detail["has_attachments"], true);
    assert_eq!(first.index.pending, 2);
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
    let detail = serde_json::to_value(&second.messages[0]).unwrap();
    assert_eq!(detail["unread"], true);
    assert_eq!(detail["starred"], false);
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
    assert_eq!(fresh.index.pending, 0);
    // Expunged messages are never returned even before the next reconciliation.
    fixture.state.vanish.store(5, Ordering::SeqCst);
    let live = fixture.adapter.search(input.clone()).await.unwrap();
    assert_eq!(live.messages.len(), 1);
    assert_eq!(fixture.uid(&live.messages[0]), 4);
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
async fn attachment_hints_match_live_listings_after_automatic_and_manual_rebuilds() {
    for attached in [true, false] {
        let mut fixture = Fixture::new().await;
        fixture.state.inbox_only.store(true, Ordering::SeqCst);
        fixture.set_boundary(7, 2);
        if !attached {
            *fixture.state.html.lock().unwrap() = Some("<p>Plain message</p>".into());
        }
        let adapter = &mut fixture.adapter;
        let original = adapter.index.clone();
        let mut config = crate::index::IndexConfig {
            database_file: fixture._dir.path().join("legacy.db"),
            key_file: fixture._dir.path().join("legacy.key"),
            status_file: fixture._dir.path().join("legacy.json"),
            ..Default::default()
        };
        for stage in ["fresh", "legacy", "automatic", "manual"] {
            if stage == "legacy" {
                adapter.index.simulate_migrated_v5().await;
            } else {
                adapter.index = original.clone();
                if stage == "manual" {
                    config.rebuild_generation += 1;
                }
                adapter.index = crate::index::Index::open(config.clone(), "test-owner".into())
                    .await
                    .unwrap();
                if stage != "fresh" {
                    assert!(matches!(
                        adapter.search(SearchInput::default()).await,
                        Err(MailError::IndexUnavailable)
                    ));
                }
                adapter.index_cycle(&adapter.index).await.unwrap();
            }
            let result = adapter.search(SearchInput::default()).await.unwrap();
            assert_eq!(result.messages.len(), 1);
            let hit = &result.messages[0];
            let listing = adapter
                .list_attachments(MessageInput {
                    message_ref: hit.message_ref.clone(),
                })
                .await
                .unwrap();
            assert_eq!(!listing.attachments.is_empty(), attached);
            assert_eq!(
                hit.has_attachments,
                (stage != "legacy").then_some(attached),
                "{stage}"
            );
        }
        assert!(
            fixture
                .commands()
                .iter()
                .all(|cmd| !cmd.starts_with("SELECT ")
                    && !cmd.contains("BODY[")
                    && !cmd.contains("STORE "))
        );
    }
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
    for recovery in ["rebuild", "generation", "restore", "restart"] {
        let directory = fixture._dir.path().join(recovery);
        let mut config = crate::index::IndexConfig {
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
        fixture.adapter.index = index.clone();
        let first = fixture.adapter.search(input.clone()).await.unwrap();
        let old_cursor = first.next_cursor.unwrap();
        let binding: [u8; 32] = Sha256::digest(
            serde_json::to_vec(&(
                "INBOX",
                &input.query,
                "ALL",
                &input.sender,
                &input.subject,
                SearchSort::Relevance,
            ))
            .unwrap(),
        )
        .into();
        let old = fixture
            .adapter
            .references
            .verify_cursor(&old_cursor, &binding)
            .unwrap();
        fixture.adapter = base_adapter.clone();
        drop(index);
        match recovery {
            "rebuild" => crate::index::Index::rebuild(config.clone()).await.unwrap(),
            "restore" => std::fs::write(&config.database_file, &backup).unwrap(),
            "restart" => (),
            "generation" => config.rebuild_generation += 1,
            _ => unreachable!(),
        }
        assert_eq!(std::fs::read(&config.key_file).unwrap(), key);
        let index = crate::index::Index::open(config, "test-owner".into())
            .await
            .unwrap();
        fixture.adapter.index = index.clone();
        if matches!(recovery, "rebuild" | "generation") {
            fixture.adapter.index_cycle(&index).await.unwrap();
        }
        let fresh = fixture.adapter.search(input.clone()).await.unwrap();
        let new_cursor = fresh.next_cursor.unwrap();
        let fresh_cursor = fixture
            .adapter
            .references
            .verify_cursor(&new_cursor, &binding)
            .unwrap();
        if recovery != "restart" {
            assert_eq!(
                old.session, fresh_cursor.session,
                "{recovery} must reproduce ID reuse"
            );
        }
        assert_ne!(old.nonce, fresh_cursor.nonce);
        assert_ne!(old_cursor, new_cursor);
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
        database_file: fixture._dir.path().join("index.db"),
        key_file: fixture._dir.path().join("index.key"),
        status_file: fixture._dir.path().join("status.json"),
        ..Default::default()
    };
    let index = crate::index::Index::open(config, "test-owner".into())
        .await
        .unwrap();
    fixture.adapter.index = index;
    fixture.task.abort();
    let _ = (&mut fixture.task).await;
    assert_eq!(
        fixture.adapter.search(input).await.unwrap_err(),
        MailError::Unavailable
    );
}

#[tokio::test]
async fn attachment_download_and_preview_preserve_bytes_and_unread_commands() {
    use base64::engine::general_purpose::STANDARD;
    let fixture = Fixture::new().await;
    let original = attachment::tests::pdf("Synthetic invoice 123");
    fixture.set_attachment("application/pdf", "BASE64", &STANDARD.encode(&original));
    let part_ref = fixture.part_ref().await;
    assert!(
        !fixture
            .commands()
            .iter()
            .any(|c| c.contains("BODY.PEEK[2]"))
    );
    let file = fixture
        .adapter
        .get_attachment(PartInput {
            part_ref: part_ref.clone(),
        })
        .await
        .unwrap();
    assert_eq!(file.bytes, original);
    assert_eq!(file.size_bytes, original.len());
    assert_eq!(file.sha256, format!("{:x}", Sha256::digest(&original)));
    let preview = fixture
        .adapter
        .read_attachment(PartInput { part_ref })
        .await
        .unwrap();
    assert_eq!(preview.text.unwrap().trim(), "Synthetic invoice 123");
    assert!(!preview.truncated);
    assert!(
        fixture
            .commands()
            .iter()
            .all(|c| !c.starts_with("SELECT") && !c.contains("STORE") && !c.contains("BODY["))
    );
}

#[tokio::test]
async fn attachments_reject_invalid_owners_types_paths_generations_and_missing_messages() {
    let fixture = Fixture::new().await;
    let part_ref = fixture.part_ref().await;
    let reference = fixture.adapter.references.verify(&part_ref).unwrap();
    let other_owner = References::new("other-owner".into(), vec![42; 32])
        .unwrap()
        .sign(reference);
    let message = fixture.reference().await;
    let commands = fixture.commands().len();
    for bad in [
        "fake".to_owned(),
        message,
        other_owner,
        fixture.adapter.references.sign(Reference::Part {
            folder: "INBOX".into(),
            generation: 7,
            uid: 42,
            path: "2] BODY[]".into(),
        }),
    ] {
        assert_eq!(
            fixture
                .adapter
                .get_attachment(PartInput { part_ref: bad })
                .await
                .unwrap_err(),
            MailError::InvalidReference
        );
        assert_eq!(
            fixture.commands().len(),
            commands,
            "invalid reference reached IMAP"
        );
    }
    // Even an authenticated path must identify an attachment in current BODYSTRUCTURE.
    for path in ["1.1", "3"] {
        let part_ref = fixture.adapter.references.sign(Reference::Part {
            folder: "INBOX".into(),
            generation: 7,
            uid: 42,
            path: path.into(),
        });
        assert_eq!(
            fixture
                .adapter
                .get_attachment(PartInput { part_ref })
                .await
                .unwrap_err(),
            MailError::InvalidReference
        );
    }
    fixture.state.generation.store(8, Ordering::SeqCst);
    assert_eq!(
        fixture
            .adapter
            .get_attachment(PartInput {
                part_ref: part_ref.clone()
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
            .get_attachment(PartInput { part_ref })
            .await
            .unwrap_err(),
        MailError::MessageNotFound
    );
    assert!(
        !fixture
            .commands()
            .iter()
            .any(|c| c.contains("BODY.PEEK[2]"))
    );
}

#[tokio::test]
async fn attachments_never_return_partial_or_oversized_downloads() {
    let mut fixture = Fixture::new().await;
    let input = PartInput {
        part_ref: fixture.part_ref().await,
    };
    assert_eq!(
        fixture
            .adapter
            .get_attachment(input.clone())
            .await
            .unwrap_err(),
        MailError::AttachmentTooLarge
    );
    assert!(
        !fixture
            .commands()
            .iter()
            .any(|c| c.contains("BODY.PEEK[2]"))
    );
    fixture.set_attachment("application/octet-stream", "BASE64", "AAECAwQF");
    fixture.adapter.limits.settings.attachment_decoded_bytes = 5;
    assert_eq!(
        fixture
            .adapter
            .get_attachment(input.clone())
            .await
            .unwrap_err(),
        MailError::AttachmentTooLarge
    );
    fixture.adapter.limits.settings.attachment_decoded_bytes = 6;
    assert_eq!(
        fixture
            .adapter
            .get_attachment(input.clone())
            .await
            .unwrap()
            .bytes,
        [0, 1, 2, 3, 4, 5]
    );
    // BODYSTRUCTURE promised eight transfer bytes. A short body must not succeed.
    fixture
        .state
        .attachment
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .body
        .pop();
    assert_eq!(
        fixture.adapter.get_attachment(input).await.unwrap_err(),
        MailError::InvalidAttachment
    );
}

#[tokio::test]
async fn attachment_deadline_includes_semaphore_wait_and_drops_cancelled_sessions() {
    let mut fixture = Fixture::new().await;
    fixture.set_attachment("text/plain", "7BIT", "hello");
    let input = PartInput {
        part_ref: fixture.part_ref().await,
    };
    fixture.adapter.limits.deadline = Duration::from_millis(50);
    let permit = fixture
        .adapter
        .limits
        .semaphore
        .acquire_many(4)
        .await
        .unwrap();
    let commands = fixture.commands().len();
    assert_eq!(
        fixture
            .adapter
            .get_attachment(input.clone())
            .await
            .unwrap_err(),
        MailError::Unavailable
    );
    assert_eq!(fixture.commands().len(), commands);
    drop(permit);
    fixture.state.delay.store(true, Ordering::SeqCst);
    assert_eq!(
        fixture
            .adapter
            .get_attachment(input.clone())
            .await
            .unwrap_err(),
        MailError::Unavailable
    );
    assert_eq!(fixture.adapter.limits.semaphore.available_permits(), 4);
    // The timeout assertions are complete; let this phase reach FETCH before cancellation.
    fixture.adapter.limits.deadline = Duration::from_secs(5);
    let adapter = fixture.adapter.clone();
    let before = fixture.state.fetch_started.load(Ordering::SeqCst);
    let task = tokio::spawn(async move { adapter.read_attachment(input).await });
    tokio::time::timeout(Duration::from_secs(1), async {
        while fixture.state.fetch_started.load(Ordering::SeqCst) == before {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    task.abort();
    let _ = task.await;
    assert_eq!(fixture.adapter.limits.semaphore.available_permits(), 4);
}

#[tokio::test]
async fn attachment_tools_and_resources_round_trip_over_authenticated_http() {
    use crate::{
        auth::{Auth, AuthMode, StaticTokenConfig},
        mcp::ProtonMcp,
        server,
    };
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use base64::engine::general_purpose::STANDARD;
    use serde_json::{Value, json};
    use tower::ServiceExt;
    let fixture = Fixture::new().await;
    let original = b"\x00\xff\x80\r\n\x01";
    fixture.set_attachment(
        "application/octet-stream",
        "BASE64",
        &STANDARD.encode(original),
    );
    let part_ref = fixture.part_ref().await;
    let uri = attachment_uri(&part_ref);
    let token = "synthetic-token-for-attachment-tests-only";
    let token_file = fixture._dir.path().join("token");
    std::fs::write(&token_file, token).unwrap();
    let auth = Auth::new(
        AuthMode::StaticToken,
        "test-owner".into(),
        Some(StaticTokenConfig { token_file }),
        None,
    )
    .await
    .unwrap();
    let app = server::router(
        ProtonMcp::new(Arc::new(fixture.adapter.clone()), "test-owner".into()),
        auth,
        vec!["localhost".into()],
        vec![],
        tokio_util::sync::CancellationToken::new(),
    );
    let request = |body: Value, authorized: bool| {
        let mut req = Request::post("/mcp")
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-11-25");
        if authorized {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        req.body(Body::from(body.to_string())).unwrap()
    };
    let get = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mail_get_attachment","arguments":{"part_ref":part_ref}}});
    let read = json!({"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":uri}});
    let preview = json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"mail_read_attachment","arguments":{"part_ref":part_ref}}});
    let before = fixture.commands().len();
    for body in [&get, &read, &preview] {
        assert_eq!(
            app.clone()
                .oneshot(request(body.clone(), false))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(fixture.commands().len(), before);
    for body in [&get, &read] {
        let response = app
            .clone()
            .oneshot(request(body.clone(), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let result: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        let resource = if body == &get {
            assert_eq!(
                result["result"]["structuredContent"]["size_bytes"],
                original.len()
            );
            assert!(result["result"]["structuredContent"].get("bytes").is_none());
            &result["result"]["content"][1]["resource"]
        } else {
            &result["result"]["contents"][0]
        };
        assert_eq!(resource["uri"], uri);
        assert_eq!(resource["mimeType"], "application/octet-stream");
        assert_eq!(
            STANDARD.decode(resource["blob"].as_str().unwrap()).unwrap(),
            original
        );
    }
    let mut link = get.clone();
    link["params"]["arguments"]["link_only"] = json!(true);
    let response = app.clone().oneshot(request(link, true)).await.unwrap();
    let linked: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    let result = &linked["result"];
    assert_eq!(result["structuredContent"]["size_bytes"], original.len());
    assert_eq!(result["content"][1]["type"], "resource_link");
    assert_eq!(result["content"][1]["uri"], uri);
    assert!(!linked.to_string().contains(&STANDARD.encode(original)));
    let response = app
        .clone()
        .oneshot(request(preview.clone(), true))
        .await
        .unwrap();
    let result: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(
        result["result"]["structuredContent"]["code"],
        "unsupported_attachment"
    );
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a0yYAAAAASUVORK5CYII=";
    for (mime, body) in [
        ("text/plain", STANDARD.encode("Bonjour é")),
        ("image/png", png.to_owned()),
    ] {
        fixture.set_attachment(mime, "BASE64", &body);
        let response = app
            .clone()
            .oneshot(request(preview.clone(), true))
            .await
            .unwrap();
        let result: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_ne!(result["result"]["isError"], true, "{result}");
        if mime == "image/png" {
            assert!(result["result"]["structuredContent"]["text"].is_null());
            assert_eq!(result["result"]["content"][1]["type"], "image");
            assert_eq!(result["result"]["content"][1]["mimeType"], mime);
            assert_eq!(result["result"]["content"][1]["data"], body);
        } else {
            assert_eq!(result["result"]["structuredContent"]["text"], "Bonjour é");
        }
    }
    let message_ref = fixture.reference().await;
    let before = fixture
        .commands()
        .iter()
        .filter(|c| c.contains("BODY.PEEK[2]"))
        .count();
    let response = app.clone().oneshot(request(json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"mail_list_attachments","arguments":{"message_ref":message_ref}}}), true)).await.unwrap();
    let result: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(result["result"]["content"][1]["type"], "resource_link");
    assert_eq!(result["result"]["content"][1]["uri"], uri);
    assert!(
        result["result"]["content"][1].get("size").is_none(),
        "transfer size must not be advertised as decoded size"
    );
    assert_eq!(
        fixture
            .commands()
            .iter()
            .filter(|c| c.contains("BODY.PEEK[2]"))
            .count(),
        before
    );
    let before = fixture.commands().len();
    for bad_uri in [
        "https://example.org/file",
        "file:///etc/passwd",
        "proton-mail://attachment/fake",
    ] {
        let response = app
            .clone()
            .oneshot(request(
                json!({"jsonrpc":"2.0","id":4,"method":"resources/read","params":{"uri":bad_uri}}),
                true,
            ))
            .await
            .unwrap();
        let result: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(result["error"]["data"]["code"], "invalid_reference");
    }
    assert_eq!(fixture.commands().len(), before);
    fixture.state.generation.store(8, Ordering::SeqCst);
    let response = app.oneshot(request(read, true)).await.unwrap();
    let result: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(result["error"]["code"], -32602);
    assert_eq!(result["error"]["data"]["code"], "stale_reference");
}

#[tokio::test]
async fn indexed_search_deadline_includes_write_gate_wait() {
    let mut fixture = Fixture::new().await;
    fixture.adapter.limits.deadline = Duration::from_millis(20);
    let held = fixture.adapter.write_gate.write().await;
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        fixture.adapter.search(SearchInput {
            query: Some("synthetic".into()),
            ..Default::default()
        }),
    )
    .await
    .expect("search ignored its deadline while waiting for the gate");
    assert!(matches!(result, Err(MailError::Unavailable)));
    assert!(fixture.commands().is_empty());
    drop(held);
}

#[tokio::test]
async fn indexer_yields_to_writes_and_does_not_restore_invalidated_content() {
    let mut fixture = Fixture::new().await;
    fixture.state.inbox_only.store(true, Ordering::SeqCst);
    fixture.state.next_uid.store(5, Ordering::SeqCst);
    fixture.state.delay.store(true, Ordering::SeqCst);
    fixture.adapter.limits.deadline = Duration::from_millis(500);
    let index = crate::index::Index::open(
        crate::index::IndexConfig {
            database_file: fixture._dir.path().join("index.db"),
            key_file: fixture._dir.path().join("index.key"),
            status_file: fixture._dir.path().join("status.json"),
            batch_size: 4,
            batches_per_cycle: 1,
            ..Default::default()
        },
        "test-owner".into(),
    )
    .await
    .unwrap();
    fixture.adapter.index = index.clone();
    let worker = tokio::spawn({
        let adapter = fixture.adapter.clone();
        let index = index.clone();
        async move { adapter.index_cycle(&index).await }
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while fixture.state.fetch_started.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    // One slow message must not force a write to wait for the rest of the batch.
    let held = tokio::time::timeout(Duration::from_secs(1), fixture.adapter.write_gate.write())
        .await
        .expect("worker held the gate across multiple message deadlines");
    assert!(!worker.is_finished());
    index.invalidate(vec!["INBOX".into()]).await.unwrap();
    drop(held);
    assert_eq!(worker.await.unwrap(), Err(MailError::IndexUnavailable));
    assert!(
        index
            .known("INBOX".into(), 7, 1, 4)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(fixture.state.fetch_started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn timed_out_index_extractions_are_recorded_and_later_messages_can_progress() {
    let mut fixture = Fixture::new().await;
    fixture.state.inbox_only.store(true, Ordering::SeqCst);
    fixture.state.next_uid.store(3, Ordering::SeqCst);
    fixture.state.delay.store(true, Ordering::SeqCst);
    // FETCH stalls until disconnect. Allow normal TLS, IMAP and database work
    // to finish within the same per-operation deadline on busy runners.
    fixture.adapter.limits.deadline = Duration::from_secs(1);
    let index = crate::index::Index::open(
        crate::index::IndexConfig {
            database_file: fixture._dir.path().join("index.db"),
            key_file: fixture._dir.path().join("index.key"),
            status_file: fixture._dir.path().join("status.json"),
            ..Default::default()
        },
        "test-owner".into(),
    )
    .await
    .unwrap();
    fixture.adapter.index_cycle(&index).await.unwrap();
    assert_eq!(fixture.state.fetch_started.load(Ordering::SeqCst), 2);
    let snapshot = index
        .snapshot(&crate::index::Search::test(
            "INBOX",
            7,
            "filter",
            "synthetic",
        ))
        .await
        .unwrap();
    let page = index
        .page(
            &crate::index::Search::test("INBOX", 7, "filter", "synthetic"),
            snapshot,
            None,
            10,
        )
        .await
        .unwrap();
    assert_eq!(page.coverage.failed, 2);
    assert_eq!(page.coverage.pending, 0);
}

#[tokio::test]
async fn priority_refresh_indexes_new_arrivals_before_the_next_poll() {
    let fixture = Fixture::new().await;
    fixture.state.inbox_only.store(true, Ordering::SeqCst);
    fixture.set_boundary(7, 2);
    let adapter = &fixture.adapter;
    let shutdown = tokio_util::sync::CancellationToken::new();
    let worker = tokio::spawn(adapter.clone().run_indexer(shutdown.clone()));
    let wait_for_uid = async |uid| {
        tokio::time::timeout(Duration::from_secs(5), async {
            while adapter.index.known("INBOX".into(), 7, uid, uid).await != Ok(vec![uid]) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("arrival should be visible before the 30-second regular poll");
    };
    wait_for_uid(1).await;
    {
        let _guard = adapter.write_gate.write().await;
        adapter
            .index
            .invalidate(vec!["INBOX".into()])
            .await
            .unwrap();
        adapter.refresh.request(["INBOX".into()]);
        fixture.set_boundary(7, 3);
    }
    wait_for_uid(2).await;
    shutdown.cancel();
    worker.await.unwrap();
}

#[tokio::test]
async fn malformed_structure_recovers_only_headers_in_a_new_read_only_session() {
    let fixture = Fixture::new().await;
    fixture.state.inbox_only.store(true, Ordering::SeqCst);
    fixture.set_boundary(7, 5);
    *fixture.state.attachment.lock().unwrap() = Some(TestAttachment {
        structure: r#"(("text" "plain" NIL NIL NIL "7BIT" 8 1)("image" "png" NIL NIL NIL "base64" 8 NIL ("inline" ()) NIL NIL) "mixed")"#.into(),
        headers: String::new(), body: String::new(),
    });
    let adapter = &fixture.adapter;
    adapter.index_cycle(&adapter.index).await.unwrap();
    let commands = fixture.commands();
    let mut retries = 0;
    for (i, cmd) in commands.iter().enumerate() {
        if cmd.contains("BODYSTRUCTURE") {
            assert_eq!(commands[i + 1], "STARTTLS");
            assert!(commands[i + 3].starts_with("EXAMINE "));
            assert!(commands[i + 4].contains("(UID BODY.PEEK[HEADER]<0."));
            retries += 1;
        }
    }
    assert_eq!(retries, 4);
    assert!(
        !commands
            .iter()
            .any(|c| c.contains("BODY.PEEK[1") || c.starts_with("SELECT"))
    );
    for (query, expected) in [("facture", 4), ("robot", 4), ("person", 4), ("bonjour", 0)] {
        let page = adapter
            .search(SearchInput {
                query: Some(query.into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(page.messages.len(), expected);
        assert!(
            page.messages
                .iter()
                .all(|m| m.header_only && m.has_attachments.is_none() && m.snippet.is_none())
        );
        assert_eq!(page.index.state, "partial");
        assert_eq!(page.index.sync_state, crate::index::SyncState::Synchronized);
        assert_eq!(
            (
                page.index.header_only,
                page.index.indexed,
                page.index.failed,
                page.index.pending
            ),
            (4, 0, 0, 0)
        );
    }
    adapter.index_cycle(&adapter.index).await.unwrap();
    assert_eq!(
        fixture
            .commands()
            .iter()
            .filter(|c| c.contains("BODYSTRUCTURE"))
            .count(),
        4
    );

    // A new arrival triggers another broken structure, but UIDVALIDITY changes
    // before the fallback connection. Never index a header from that generation.
    fixture.set_boundary(7, 6);
    fixture
        .state
        .rotate_after_structure
        .store(true, Ordering::SeqCst);
    assert_eq!(
        adapter.index_cycle(&adapter.index).await,
        Err(MailError::StaleReference)
    );
    assert!(fixture.commands().last().unwrap().starts_with("EXAMINE "));
}
