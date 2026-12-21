# Mail adapter

The mail adapter translates typed reads and organization operations into IMAP commands and complete send requests into SMTP transactions against Bridge. It uses `async-imap` with its Tokio runtime feature and `tokio-rustls` for the TLS upgrade. `mail-parser` decodes bounded MIME headers and text. [Async IMAP and STARTTLS](https://docs.rs/async-imap/latest/async_imap/) · [Tokio TLS](https://docs.rs/tokio-rustls/latest/tokio_rustls/) · [MIME parser](https://docs.rs/mail-parser/latest/mail_parser/)

## Bridge certificate verification

Bridge's generated self-signed certificate has the CA flag set and an IP subject alternative name for `127.0.0.1`. A conventional Web PKI leaf validator rejects its CA flag. The adapter instead pins the exact DER bytes of the exported public certificate, checks its validity interval, configured IP/DNS subject alternative name and key usage constraints, and verifies TLS handshake signatures. The PEM file accepts one through eight pinned certificates to support a planned rotation. The adapter does not use OS trust roots, trust arbitrary certificates signed by a pin or offer a verification bypass. The helper supplies the public certificate and the expected name `127.0.0.1`. An unexpected certificate change blocks publication and requires matching state to be restored. [Bridge certificate generation](https://github.com/ProtonMail/proton-bridge/blob/master/internal/certs/tls.go)

## Session lifecycle

Acquire a permit from a shared Tokio semaphore, connect to Bridge at a configured numeric loopback address, upgrade with STARTTLS, and validate the expected server name and Bridge public certificate. Only then present the Bridge credential. Each tool call owns a fresh session. Folder selection in one call therefore cannot affect a concurrent read. Apply one deadline to the permit wait, connection, TLS upgrade and command execution. On completion, cancellation or timeout, release the permit and close the connection.

| Operation | IMAP work | Data crossing into the MCP server |
|---|---|---|
| List folders | `LIST` and filter nonselectable entries. | Folder names and flags. |
| [Monitor arrivals](mcp-events.md) | `EXAMINE`, bounded UID searches and shared `BODY.PEEK` header fetches for active filters. | UIDVALIDITY, UIDNEXT, matched headers and internal dates. |
| Search without `query` | Read bounded date-ordered batches from the encrypted index. Use `EXAMINE` and `UID SEARCH` to validate generation, existence and filters, then fetch matching headers in batches. | Headers and internal dates for the returned page. |
| Search with `query` | Take candidates from the encrypted index snapshot. Use `EXAMINE` and UID searches to check the folder generation, existence and structured filters, then fetch matching headers. | Live headers and internal dates for the returned page; bounded body previews come from the index. |
| Read | `EXAMINE`, verify the message reference, inspect `BODYSTRUCTURE`, choose the appropriate text part and issue bounded `UID FETCH` with `BODY.PEEK`. | Envelope, MIME headers and selected text bytes. |
| List attachments | Verify the message reference in the same folder and inspect `BODYSTRUCTURE`. Fetch individual MIME headers with `BODY.PEEK` if needed to resolve a filename. | MIME part paths, content types, names and transfer sizes. |
| Get/read attachment or read resource | Authenticate a part reference, `EXAMINE`, validate UIDVALIDITY and the current `BODYSTRUCTURE`, then fetch only that part's MIME headers and bounded body with `UID FETCH BODY.PEEK`. | One attachment's transfer bytes, decoded original file and optional preview. |

For `mail_search`, MCP compares the first From address and decoded subject locally, using cached values for preselection and live header values for the final check. The same header fetch requests FLAGS for unread and starred status. The optional attachment filter checks cached MIME metadata after live validation. Arrival monitors continue to use IMAP FROM and SUBJECT semantics.

Prefer the plain-text part of a multipart alternative. For HTML-only mail, extract readable text without loading external content. Before truncating read or index output, collapse runs of at least eight invisible padding characters separated only by whitespace. Preserve ordinary whitespace, isolated joiners and plain text. This does not change draft content, attachments or transfer limits. Enforce limits on fetched and decoded bytes and set `truncated` when the returned text is partial. An attachment's metadata should never require a full-message fetch. `EXAMINE` and `BODY.PEEK` preserve the unread flag. [IMAP specification](https://www.rfc-editor.org/rfc/rfc9051.html)

## Bridge BODYSTRUCTURE compatibility

MCP uses the standard `imap-proto` parser. Some Bridge versions return an empty disposition parameter list such as `("inline" ())` or [Go-style escapes](https://github.com/ProtonMail/gluon/blob/7e800978ab4a/imap/params.go#L88-L101) in metadata. The [IMAP grammar](https://www.rfc-editor.org/rfc/rfc3501.html#section-9) requires `NIL` or one or more parameter pairs. A backslash in a quoted string can escape only a double quote or another backslash.

On a header response parsing failure or missing structure, the indexer drops the session. Within the original deadline it opens a fresh verified session, uses `EXAMINE` to recheck UIDVALIDITY and requests the same UID with only `BODY.PEEK[HEADER]` capped at 64 KiB. It indexes decoded subject, sender and recipients if available. No MIME part is inferred. A generation change stops the pass. Ordinary reads and attachment tools still require a usable structure. See [diagnosing failed entries](search-index.md#diagnosing-failed-entries) for warning codes and retry behavior.

## Resource limits

Each call has a 30-second deadline covering the permit wait and all network work, with at most four concurrent IMAP sessions. Each session accepts at most 4 MiB of cumulative response bytes. Before passing plaintext to the IMAP parser, the wire guard rejects protocol lines above 64 KiB, nesting beyond 64 levels and declared literals exceeding the remaining transfer budget. MIME traversal has its own stricter limits below. Headers are fetched with a 64 KiB cap, the selected text part with a 256 KiB transfer cap, and decoded output is limited to 64 KiB. A partial text result sets `truncated`; backend responses that exceed structural or wire budgets return `mail_unavailable`.

For explicit `folder_role` searches, the adapter resolves the same fixed Bridge names used by `mail_list_folders` and confirms the selected folder is selectable through live `LIST` before `EXAMINE`. Cursor verification uses the resolved wire name and checks the live UIDVALIDITY.

The default folder-listing limit is 4,096 folders. MIME traversal defaults to at most 128 leaf parts and 32 levels. Search validates [up to eight batches](search-index.md#search-and-pagination) per call in one session, each with up to 512 indexed UIDs for browsing or 64 for text queries. Header fetches use batches of up to ten. Sparse filters can return empty pages with a continuation. These operational limits are application-owned defaults in `MailLimits`; the internal `IndexConfig` supplies separate query, snapshot, background extraction and synchronization budgets. Neither exposes these bounds as TOML options.

Folder names returned by `LIST` are decoded from IMAP modified UTF-7 for display; references retain the original wire name. MIME text uses the declared charset and transfer encoding; encoded headers and attachment parameter names are decoded through `mail-parser`. The reference key is a raw file of 32–4,096 bytes and is independent of every login credential.

Attachment retrieval accepts only authenticated `Part` references with canonical positive numeric MIME paths. It checks that the current structure still identifies an attachment, checks the advertised transfer size before fetching, and requests one byte beyond that size to detect inconsistent or partial responses. The complete response must match BODYSTRUCTURE's transfer size. Base64 and quoted-printable are decoded strictly; unknown encodings fail. Identity encodings preserve bytes. Charset decoding is performed only for previews, never downloads. Defaults cap transferred attachments at 3 MiB, decoded files at 2 MiB and preview text at 64 KiB. No attachment contents enter the search index.

PDF text extraction runs Poppler as a child process with fixed arguments, cleared environment except executable lookup PATH, piped input/output and discarded diagnostics. No attachment filename becomes a command argument, and no shell is invoked. On Linux and macOS, the output pipe, wall time and CPU time are bounded; Linux additionally limits the child's address space. The shared mail permit remains held throughout extraction. Timeout or cancellation kills the child; no detached extraction work or persisted plaintext file remains. The deployment image includes `poppler-utils`. Native builds need `pdftotext` on PATH for PDF previews; missing/failed extraction returns `extraction_unavailable`. This is text extraction only, not OCR or active-document execution. [Attachment contract and limits](mail-tools.md#attachment-reading-and-downloads)

## Message identity and pagination

Two folders may both contain UID 42. A resynchronized folder can also assign UID 42 to a different message. Authenticate a versioned message-reference payload covering the mailbox owner, folder identity, UIDVALIDITY and UID using the reference key. Include the reference type in the authenticated data so, for example, a cursor cannot be accepted as a message reference. Verify its authenticity and match its mailbox owner to the one resolved for the request before using any embedded identifiers. A part reference additionally binds the MIME part path.

New folder, message and part references use a compact v2 binary payload. It contains the version, type and length-prefixed wire folder name, followed by two 32-bit integers for message identity when present and the path for parts. The full HMAC-SHA256 covers a v2 prefix, the length-prefixed owner and the payload. Only the payload and tag travel to the client as two Base64URL strings. Verify the tag before decoding identifiers. Existing v1 JSON references remain valid with the same key and owner. Compare authenticated identifiers when checking message identity across versions. Search cursors use a single Base64URL string with a separate v2 type, UIDVALIDITY, instance nonce, session ID, position and full HMAC-SHA256 tag. The tag also authenticates the digest of the repeated folder, search terms, sort and filters. The encrypted snapshot holds candidate state. Text cursors are 115 characters and browse cursors are 120, independent of folder length.

Each search captures the upper UID from `EXAMINE`. A chronological browse also captures the largest indexed row ID and continues below the last examined received-time and UID pair. A text query snapshots the ranked UIDs and continues at a candidate offset. The adapter signs this position, the snapshot and instance identifiers, folder generation and a digest of the query, filters and effective sort. It restores index order even if Bridge returns headers out of order. Removed messages can disappear from results.

### What happens when a reference is reused

```mermaid
sequenceDiagram
    participant C as MCP client
    participant S as MCP server
    participant A as Mail adapter
    participant B as Bridge
    C->>S: mail_read with message_ref
    S->>A: Read for resolved mailbox owner
    A->>A: Verify reference signature and owner
    A->>B: EXAMINE folder
    B-->>A: Current UIDVALIDITY
    alt Folder generation matches
        A->>B: UID FETCH using BODY.PEEK
        B-->>A: Selected MIME part
        A-->>S: Envelope and decoded text
        S-->>C: Structured result
    else Folder generation changed
        A-->>S: stale_reference
        S-->>C: Tool error, repeat search
    end
```

## Indexed search

The index worker reuses the same TLS, read-only IMAP and reference boundaries. It has a separate bounded extraction path so public `mail_read` output truncation does not silently define search coverage. Indexed search candidates are checked against the current Bridge folder generation, message existence and structured filters before returning references. Its cursors bind the owner, folder generation, query/filter/sort digest, snapshot ID, position and a random nonce generated whenever the index opens. An absent or different instance nonce returns `cursor_expired`, including when a rebuild or restore reuses a snapshot ID. Snapshots expire after the internal five-minute lifetime and on restart; they do not incorporate matches indexed after the first page. [Index lifecycle](search-index.md)

## Adapter checks

[Observability](observability.md#signal-catalog) measures permit/lock waits, connection, STARTTLS, certificate verification and login separately. Read deadlines and attachment transfer/decoding/preview limits produce bounded counters; telemetry never includes protocol lines, folder names or message/attachment identifiers.

Use a synthetic IMAP fixture with two folders that reuse a UID, an unread multipart message, and a large attachment. Check stale references after a UIDVALIDITY change, continuation after an empty bounded scan, cancellation during a fetch, and certificate mismatch before login. Verify that a metadata-only lookup transfers no attachment payload and leaves the message unread.

[Documentation index](README.md) · [Shared glossary](glossary.md) · [Mail tool contract](mail-tools.md)

## Explicit write boundary

The existing read paths keep EXAMINE and BODY.PEEK. Separate `writing.rs` methods
use SELECT only for authorized mutations, authenticate opaque references, verify
UIDVALIDITY/existence, and use targeted Seen/Flagged updates or UIDPLUS mappings.
They never issue EXPUNGE, CLOSE, Deleted flags or folder deletion. Supported draft
replacement and label removal are multi-command operations with explicit partial
results. SMTP authenticates only after the same certificate/name verification.
[Full write behavior, source evidence and limitations](mail-writes.md)

A shared asynchronous lock serializes local IMAP writes against indexed searches
and each bounded background operation. The worker releases it between message
fetches and database updates, so a queued write need not wait for a whole indexing
cycle. Lock waits, semaphore waits and network work share the mail deadline.
A process-local worker revision changes before a content/location mutation. Every
worker database operation checks its captured revision under the database mutex;
a write therefore rejects stale extraction results and checkpoint updates even
when their async caller was cancelled. A later pass reuses committed progress.

Affected folders are marked for reconciliation without deleting their documents,
checkpoints or candidate snapshots. Every candidate is still checked live, so a
removed UID cannot appear in results; new occurrences enter through the arrival
scan, and bounded reconciliation removes cached rows for absent UIDs. Read-state
changes retain cached text because searches check Seen live; star changes mark
only the Starred view for reconciliation. All writes share the active index.
