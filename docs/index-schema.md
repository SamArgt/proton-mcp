# Index database schema

This page describes the encrypted search cache at schema version **5**. The [schema module](../src/index/schema.rs) applies the attachment column and [coverage migration](../src/index/coverage.sql) to the embedded [base schema](../src/index/schema.sql) and validates the resulting definitions. See [Full-text search index](search-index.md) for database locations, access, synchronization and rebuild commands.

## Conventions and relationships

One database belongs to one mailbox-owner/account binding. Each folder has one current IMAP UIDVALIDITY generation. A message occurrence is identified by `(folder, generation, uid)`; the same Proton message appearing under multiple labels can have multiple rows. Internal SQLite row IDs are not public message references.

Types and constraints below are the declared SQL definitions. These are ordinary SQLite tables, not `STRICT` tables. Boolean fields use integer `0`/`1` in application writes; they have no SQL boolean `CHECK` constraint. Timestamps are integer Unix seconds. Nullable fields are identified explicitly. The four folder counters, header-only flag and retry stage default to zero.

`documents.folder` and `sessions.folder` refer logically to `folders.name`, with the same `generation`. There are **no declared foreign keys**. The application deletes dependent documents and sessions in a transaction when a folder disappears or its UIDVALIDITY changes. `documents_fts.rowid` maps to `documents.id`; triggers maintain that relationship. Text-query UID lists are immutable snapshots, so they can retain UIDs of subsequently deleted messages until the session expires; live IMAP validation removes those candidates from returned pages.

## Account binding

`account_binding` contains exactly one row in a valid initialized database.

| Column | SQL type and constraints | Meaning |
|---|---|---|
| `singleton` | `INTEGER PRIMARY KEY CHECK(singleton = 1)` | The only permitted binding key. The constraint allows at most one row; startup additionally requires a row to exist. |
| `owner` | `TEXT NOT NULL` | Internal binding derived from the configured mailbox owner and the authoritative Proton account identity published by the helper. |

This binding is separate from authentication credentials and contains neither the SQLCipher key nor an MCP token. It is checked before reusing indexed content.

## Folder checkpoints

`folders` stores one row per selectable folder known to the index worker.

| Column | SQL type and constraints | Meaning |
|---|---|---|
| `name` | `TEXT PRIMARY KEY` | Original IMAP wire folder name, including modified UTF-7 encoding, as carried in folder references and document/session rows. The application always supplies a non-null name; the SQL declaration does not add `NOT NULL`. |
| `generation` | `INTEGER NOT NULL` | Current IMAP UIDVALIDITY. A change discards the old folder's content and snapshots. |
| `next_uid` | `INTEGER NOT NULL` | Upper UID boundary of the next descending historical/reconciliation range; `0` means that pass has finished. The next cycle starts a new pass from the current upper bound. |
| `expected` | `INTEGER NOT NULL` | Message count reported by the most recent successful folder examination. Used to estimate pending coverage. |
| `last_synced` | `INTEGER`, nullable | Completion time of the latest full historical/reconciliation pass. `NULL` means none has completed. |
| `upper_uid` | `INTEGER NOT NULL` | Boundary for the separate new-arrival scan. Initialized from the folder's upper UID at discovery and advanced as arrival ranges finish. Historical scanning covers the initial range. |
| `indexed_count` | `INTEGER NOT NULL DEFAULT 0` | Searchable occurrences including header-only and truncated entries. The API subtracts header-only entries from this count. |
| `failed_count` | `INTEGER NOT NULL DEFAULT 0` | Occurrences without usable indexed text. |
| `header_only_count` | `INTEGER NOT NULL DEFAULT 0` | Occurrences searchable only by header text. |
| `truncated_count` | `INTEGER NOT NULL DEFAULT 0` | Number of successfully indexed documents with partial text. |

The two UID boundaries let newly arrived messages be indexed without restarting historical progress. They are UID range boundaries, not message counts: gaps in UIDs are normal.

## Searchable documents

`documents` stores decoded searchable text and extraction state. A unique constraint on **`(folder, generation, uid)`** prevents duplicate occurrences within one folder generation and supports upserts and UID-range lookups.

| Column | SQL type and constraints | Meaning |
|---|---|---|
| `id` | `INTEGER PRIMARY KEY AUTOINCREMENT` | Never-reused internal ID used by FTS5 and the browse snapshot boundary. |
| `folder` | `TEXT NOT NULL` | Folder name, logically associated with `folders.name`. |
| `generation` | `INTEGER NOT NULL` | UIDVALIDITY to which this occurrence belongs. |
| `uid` | `INTEGER NOT NULL` | Message UID within that folder generation. |
| `received_at` | `INTEGER`, nullable | IMAP internal date in Unix seconds, independent of the message Date header. |
| `received_key` | `INTEGER`, generated virtual column | Received time or the smallest signed 64-bit integer for an undated occurrence. |
| `subject` | `TEXT NOT NULL` | Decoded subject, or an empty string when absent. |
| `sender` | `TEXT NOT NULL` | Decoded sender, or an empty string when absent. |
| `recipients` | `TEXT NOT NULL` | Decoded recipient entries joined with spaces for indexing. |
| `body` | `TEXT NOT NULL` | Bounded decoded body text, including readable text extracted from HTML. |
| `truncated` | `INTEGER NOT NULL` | `1` when extraction was partial or a fetch/output limit was reached; otherwise `0`. |
| `failed` | `INTEGER NOT NULL` | `1` when extraction failed without recoverable headers; such rows are excluded from text matches but can still be browsed. |
| `has_attachments` | `INTEGER`, nullable | Whether any MIME leaf qualifies for attachment listing. Unknown for entries indexed before version 4 or without a successful extraction. |
| `header_only` | `INTEGER NOT NULL DEFAULT 0` | Searchable headers with no body. |
| `retry_stage` | `INTEGER NOT NULL DEFAULT 0` | Consecutive incomplete extractions capped at four. Legacy failures start with the first delay. |
| `retry_bridge` | `TEXT`, nullable | Last known Bridge version for the retry schedule. |
| `failed_at` | `INTEGER`, nullable | Most recent failed attempt time, used for retry cooldown; cleared to `NULL` after successful extraction. |

A newly failed occurrence gets empty searchable fields. Recovered headers survive unsuccessful retries and remain searchable with `failed = 0` and `header_only = 1`. A successful upsert replaces the text and resets failure state while retaining the original row ID and date. Attachment bytes, raw MIME messages, message flags and encryption keys are not stored in this table. Read/unread and other structured search filters are checked live against Bridge.

## Full-text structures and triggers

`documents_fts` is an FTS5 virtual table with four searchable columns: `subject`, `sender`, `recipients` and `body`. Its configuration is:

```sql
CREATE VIRTUAL TABLE documents_fts USING fts5(
    subject, sender, recipients, body,
    content='documents', content_rowid='id',
    tokenize='unicode61 remove_diacritics 2'
);
```

It uses `documents` as external content, with the same row ID. FTS5 maintains token postings and positions for word/phrase matching. It is not a second application table of complete message bodies. The tokenizer supplies Unicode case folding and diacritic removal; the query parser exposes only the controlled [query syntax](search-index.md#search-and-pagination).

| Trigger | Event | Effect |
|---|---|---|
| `documents_ai` | After insert | Adds the new row's four searchable fields to FTS5. |
| `documents_ad` | After delete | Removes the old row's tokens with FTS5's special `delete` command. |
| `documents_au` | After update | Removes the old tokens, then adds the new fields. |
| `header_only_ai`, `header_only_ad`, `header_only_au` | Insert, delete or change to header-only status | Adjusts the per-folder header-only counter. |

The schema enables FTS5 `secure-delete`. Connection initialization also enables SQLite `secure_delete`; this does not promise erasure from filesystem snapshots or backups. The search joins FTS matches to `documents`, restricting folder, generation and `failed = 0`, and orders by weighted BM25, descending received time and descending UID. Explicit date ordering skips BM25.

FTS5 owns its shadow tables (`documents_fts_data`, `documents_fts_idx`, `documents_fts_docsize` and `documents_fts_config`). They hold engine-managed index blocks, segment lookup data, token counts and settings. Application code must update `documents` and let the triggers maintain FTS rather than editing shadow tables. `documents_browse` supports range seeks by folder, generation, descending `received_key` and descending UID. The same triggers maintain coverage counters on each folder, so starting a search or publishing status does not scan document rows.

## Search snapshots

`sessions` holds bounded, short-lived indexed-search snapshots in the encrypted database.

| Column | SQL type and constraints | Meaning |
|---|---|---|
| `id` | `INTEGER PRIMARY KEY AUTOINCREMENT` | Internal snapshot identifier. SQLite tracks the sequence in its engine-owned `sqlite_sequence` table. |
| `folder` | `TEXT NOT NULL` | Folder searched. |
| `generation` | `INTEGER NOT NULL` | UIDVALIDITY captured for the snapshot. |
| `filter` | `TEXT NOT NULL` | Base64-encoded SHA-256 digest binding the folder, optional text query, effective sort and structured filters. |
| `expires` | `INTEGER NOT NULL` | Absolute expiry time, five minutes after snapshot creation. |
| `candidates` | `TEXT NOT NULL` | JSON containing snapshot coverage and either the ordered full-text UIDs or the original maximum UID and document ID for browsing. |

Internal limits cap each UID list at 10,000 results and concurrent stored snapshots at 32. A new search removes expired snapshots and evicts the oldest remaining snapshot at capacity. Consuming the final page also deletes its snapshot. All sessions are deleted on index open.

The signed client cursor contains the snapshot ID, offset or date/UID position, generation and a random identifier for the running index instance. Its signature also covers the digest computed from the repeated search arguments. That instance identifier exists only in memory and is renewed on each open. An old cursor therefore expires after restart, rebuild or backup restore, even when the new database reuses a snapshot ID. It is not a schema column or a persistent secret.

## Schema version

`PRAGMA user_version` is SQLite database-header metadata, not an application table. Initialization creates the schema, sets version **5** and inserts the account binding in the same transaction. An empty version-zero database can be initialized; every nonempty database must match the exact schema and account binding for version 3, 4 or 5.

Versions 3 and 4 gain header coverage counters and retry metadata in one transaction. Version 3 also gains a nullable attachment indicator. Existing rows keep their text, IDs and checkpoints. No historical messages are fetched for this upgrade. Earlier binaries cannot open the upgraded cache. An explicit increase of `index.rebuild_generation` requests a reset before schema validation. Its applied value is stored outside SQLite in `search.db.generation`, not in an application table or `user_version`. Development changes update the current schema directly, with an explicit rebuild for incompatible disposable caches. Normal restarts preserve content and checkpoints while expiring search snapshots.

For operations, follow [schema behavior](search-index.md#schema-and-rebuilds) and [recovery/rebuild](search-index.md#recovery). For schema changes, follow [development guidance](development.md#index-schema).

[Documentation index](README.md) · [Full-text search index](search-index.md)
