# Mail adapter

The mail adapter translates typed operations into IMAP commands against Bridge. Use `async-imap` with its Tokio runtime feature and `tokio-rustls` for the TLS upgrade. Use `mail-parser` to decode bounded MIME headers and text. [Async IMAP and STARTTLS](https://docs.rs/async-imap/latest/async_imap/) · [Tokio TLS](https://docs.rs/tokio-rustls/latest/tokio_rustls/) · [MIME parser](https://docs.rs/mail-parser/latest/mail_parser/)

## Session lifecycle

Acquire a permit from a shared Tokio semaphore, connect to Bridge on loopback, upgrade with STARTTLS, and validate the expected server name and Bridge public certificate. Only then present the Bridge credential. Each tool call owns a fresh session. Folder selection in one call therefore cannot affect a concurrent read. Apply one deadline to the permit wait, connection, TLS upgrade and command execution. On completion, cancellation or timeout, release the permit and close the connection.

| Operation | IMAP work | Data crossing into the MCP server |
|---|---|---|
| List folders | `LIST` and filter nonselectable entries. | Folder names and flags. |
| Search | Open the folder with `EXAMINE`, read UIDVALIDITY, and issue UID searches over bounded UID ranges with encoded filter values. Fetch matching envelopes in batches. | Headers and internal dates for the returned page. |
| Read | `EXAMINE`, verify the message reference, inspect `BODYSTRUCTURE`, choose the appropriate text part and issue bounded `UID FETCH` with `BODY.PEEK`. | Envelope, MIME headers and selected text bytes. |
| List attachments | Verify the message reference in the same folder and inspect `BODYSTRUCTURE`. Fetch individual MIME headers with `BODY.PEEK` if needed to resolve a filename. | MIME part paths, content types, names and transfer sizes. |

Prefer the plain-text part of a multipart alternative. For HTML-only mail, extract readable text without loading external content. Enforce limits on fetched and decoded bytes and set `truncated` when the returned text is partial. An attachment's metadata should never require a full-message fetch. `EXAMINE` and `BODY.PEEK` preserve the unread flag. [IMAP specification](https://www.rfc-editor.org/rfc/rfc9051.html)

## Message identity and pagination

Two folders may both contain UID 42. A resynchronized folder can also assign UID 42 to a different message. Authenticate a versioned message-reference payload covering the mailbox owner, folder identity, UIDVALIDITY and UID using the reference key. Include the reference type in the authenticated data so, for example, a cursor cannot be accepted as a message reference. Verify its authenticity and match its mailbox owner to the one resolved for the request before using any embedded identifiers. A part reference additionally binds the MIME part path.

For the first search page, anchor the scan at the folder's upper UID boundary. Visit UID ranges in descending order. Sign the folder generation, owner, normalized filter digest and next unexamined UID boundary into the cursor. When a page fills partway through a range, resume below the last result returned so remaining matches in that range are retained. When a fully examined range exhausts the scan budget, resume below that range. New arrivals above the original boundary wait for a fresh search. Expunged messages can disappear between pages.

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

## Adapter checks

Use a synthetic IMAP fixture with two folders that reuse a UID, an unread multipart message, and a large attachment. Check stale references after a UIDVALIDITY change, continuation after an empty bounded scan, cancellation during a fetch, and certificate mismatch before login. Verify that a metadata-only lookup transfers no attachment payload and leaves the message unread.

[Documentation index](README.md) · [Shared glossary](glossary.md) · [Mail tool contract](mail-tools.md)
