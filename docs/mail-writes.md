# Mail writes

[Observability](observability.md#signal-catalog) distinguishes rejected, applied, unchanged, partial and unknown write outcomes, SMTP acceptance and receipt replays. It measures write/receipt waits and persistence failures without exporting idempotency keys or mail fields. Telemetry loss never changes receipt persistence or authorizes a retry.

Seven opt-in tools extend the six existing read tools. Each affects one message;
there is no permanent deletion, empty-Trash operation, batch API, attachment
upload, rich-text composition, scheduling or folder/label administration.

## Tools and results

| Tool | Required input | Additional server scope |
|---|---|---|
| `mail_create_draft` | `to`, `subject`, `body`; optional `cc`, `bcc` arrays | `mail.write` |
| `mail_update_draft` | `message_ref`, `expected_revision`, `patch` with any content fields | `mail.write` |
| `mail_send` | `idempotency_key`, `content` containing the complete draft-content fields | `mail.send` |
| `mail_set_read_state` | `message_ref`, `read` boolean | `mail.read_state` |
| `mail_set_starred` | `message_ref`, `starred` boolean | `mail.write` |
| `mail_move` | `message_ref`, `destination_ref` | `mail.write` |
| `mail_update_labels` | `message_ref`, `add` and/or `remove` arrays of existing label references | `mail.write` |

All requests also require baseline `mail.read`. Unknown fields are rejected.
Addresses are literal ASCII mailbox addresses, without display names. Managed deployments use the account's first published address as the sender;
standalone deployments require `standalone.sender`. Bodies are plain UTF-8 text. New messages have generated
Message-ID and Date headers. Subject/header injection is rejected; Bcc is stored
in drafts but appears only in the SMTP recipient envelope when sending.

Ordinary writes return `message_ref` and `outcome`: `applied`, `unchanged`, or
`partial`. Draft saves can also return `revision`; replacements include
`previous_message_ref` (the Trash reference if retirement was confirmed).
Use returned references: folder moves and label removal can change a UID.
A partial result requires inspection, not blind retry. Transport failure or
cancellation after a write may instead return `outcome_unknown`, without a new
reference. This is not a transaction rollback guarantee.

## Drafts

Call `mail_read` with `draft: true` to obtain a complete `content` object,
`revision`, `message_ref` and `starred` state. This read uses `EXAMINE` and
`BODY.PEEK`, never marks mail read and fails rather than returning truncated
composition content. Ordinary `mail_read` remains the bounded preview API.
Only single-part plain-text drafts from the configured sender are supported.
Attachments, rich text, display-name addresses, reply/thread headers, unsupported
flags, duplicate composition headers, non-UTF-8/ASCII body charsets and decoding
problems are rejected to avoid silently discarding them. Valid Unicode, including
a literal replacement character (`�`), is preserved; malformed UTF-8 bytes are
rejected instead of being silently replaced.

`mail_update_draft` checks the current revision, preserves omitted fields and the
star, appends the replacement, verifies its complete content, then moves the old
draft to Trash. A conflict detected before append writes nothing. Later failure
can leave both drafts; the result identifies the confirmed replacement. There
is no expunge fallback. Bridge imports new drafts as read, so updating an unread
draft is rejected. Marking it read requires the separate tool and its independent
approval; a draft workflow must never do that implicitly.

IMAP writes are serialized locally. Independent SMTP submissions share the bounded mail-session capacity and can run concurrently. Revision checks detect changes and missing
UIDs but do not provide cross-client compare-and-swap or a multi-command IMAP
transaction. Another client can still act between checks. New drafts are read;
no write tool other than `mail_set_read_state` sets or clears an existing
message's `\Seen` flag.

## Organization

`mail_list_folders` adds `kind` (`folder`, `label`, `virtual`, `unknown`) and an
optional system `role`. Classification uses Bridge's system names and namespace
prefixes. Unknown and virtual views are not move destinations. Moves and label
updates require a message reference from its real folder. Destination Drafts is
unsupported; use the draft tools to compose. Moving to the current folder,
including Trash, returns `unchanged` without an IMAP MOVE.

Stars/read state use targeted `UID STORE +/-FLAGS.SILENT`, preserving other
flags. Moves require `MOVE` and `UIDPLUS`; the result is bound to the returned
COPYUID mapping. There is no `COPY + Deleted + EXPUNGE` fallback.

Labels are Proton folder views. Adding uses UID COPY. Removal first obtains a
mapping for the exact message in the label view, then UID MOVEs that instance
back to its original real folder. This can replace the original folder UID, so
the tool returns its latest reference. Removal from Drafts or Trash is rejected:
Gluon's destination replacement path can call Bridge deletion behavior there.
Multiple label changes are sequential and can partially complete; duplicates or
overlapping add/remove references are rejected before writes.

These choices are based on pinned Bridge 3.27.2 and its Gluon commit
`7e800978ab4a`. [Bridge connector](https://github.com/ProtonMail/proton-bridge/blob/v3.27.2/internal/services/imapservice/connector.go)
· [Gluon actions](https://github.com/ProtonMail/gluon/blob/7e800978ab4a/internal/state/actions.go)
· [Proton label behavior](https://proton.me/support/labels-in-bridge)

## Sending and durable receipts

`mail_send` accepts one complete content snapshot. To send a saved draft, read its
complete draft view and submit that content. Sending does not update or retire
the saved draft. Bridge creates its own Sent copy; MCP does not append another.
SMTP uses the same pinned certificate and verified server name as IMAP, requires
STARTTLS before authentication, and aborts before DATA if any recipient is
rejected. There is no automatic SMTP retry.

Use a unique `idempotency_key` of 16–128 ASCII letters, digits, hyphens or
underscores. The result contains `outcome` and `replayed`:

| Outcome | Meaning |
|---|---|
| `accepted` | Bridge returned final SMTP 250; this is not a delivery receipt. |
| `rejected` | Submission was not accepted, or setup/recipient validation failed before DATA. |
| `unknown` | DATA may have been accepted, or a previous attempt was interrupted. Do not send again with a fresh key. |

A small atomic JSON receipt file stores the account binding, idempotency key,
keyed request digest and outcome, without recipients, subject, body or credentials.
The digest covers the complete content and configured sender, using the existing
reference key with a distinct purpose prefix. A pending receipt is synced before
network submission. Replaying a completed key returns its outcome; replaying a
pending key returns unknown; changing content under an existing key returns
`idempotency_conflict`. A crash cannot turn a pending receipt into permission to
resend. This reduces duplicate sends; it does not promise exactly-once delivery.

Receipt lookup/reservation and completion use short, serialized storage operations on
blocking workers. Neither the receipt lock nor its storage permit spans SMTP or
mail-capacity waits. Concurrent requests for the same key reserve it atomically;
a pending replay returns unknown immediately, while unrelated submissions and
completed replays can proceed. Filesystem work already started may finish after
request cancellation, retaining the process lock until it completes. SMTP starts
only after the pending receipt has been durably saved. Cancellation cannot turn
an unfinished reservation into permission to resend.

The send-receipt directory is private to MCP (0700; files 0600) with an exclusive
process lock. Compose mounts the separate `send-receipts` volume only in MCP.
Managed deployments use `/var/lib/proton-mcp/sends`; standalone deployments use
`sends/` below their configured state directory. Include receipts and their matching reference key
in [stopped-stack backups](deployment-compose.md#recovery-and-backups).
The configured `max_receipts` cap blocks new sends without evicting old records.
Storage failure prevents new sends; a failure to persist an SMTP outcome reports
unknown. Restart and search-index rebuild retain receipts. Do not delete this
volume to fix indexing or Bridge login. An explicit operator reset loses duplicate
protection and does not authorize resending uncertain messages.

## Configuration and acceptance

`[write.permissions]` has independent `write`, `read_state`, and `send` booleans,
all false by default. No-auth mode rejects enabled writes at startup. Static-token
grants apply to every bearer-token holder; OAuth intersects token scopes with
these deployment grants. Configure the separate [client approval policies](codex-plugin.md#independent-write-approvals).

Fixed content limits: 32 KiB serialized content, 50 recipients and 16 label changes.
Configurable defaults: 60 ordinary writes and 10 sends per minute, 10,000 receipts. Counters are process-local fixed
60-second windows. Write queue/semaphore waits and network work share the mail
deadline. Internal wire and HTTP request limits accommodate the supported MIME and response data. See [example configuration](../deploy/config.example.toml).

Synthetic tests cover permissions before backend access, targeted flags, UID
mappings, conflicts, draft verification/retirement, TLS before SMTP credentials,
recipient rejection, Bcc, duplicate keys and interrupted submissions. They do
not establish Proton's live behavior or client prompts. Before enabling writes
on a provisioned deployment, exercise every tool on synthetic messages, verify
unread state after all other writes, test concurrent edits/partial failures,
check Sent/Bcc, restart with pending receipts, and confirm independent read-state
and send prompts (including cancellation) on the actual client and route. No
real-mailbox or hosted-client acceptance is implied by local tests.

[Mail contract](mail-tools.md) · [Authentication](authentication.md) · [Deployment](deployment.md)
