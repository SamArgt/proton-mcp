# Index database schema

This page describes the encrypted search cache at schema version **2**. The authoritative definitions are the embedded [initial baseline](../src/index/migrations/001_initial.sql) and [account-binding migration](../src/index/migrations/002_account_binding.sql), registered by the [migration module](../src/index/migrations.rs). See [Full-text search index](search-index.md) for database locations, access, synchronization, upgrades and rebuild commands.

## Conventions and relationships

One database belongs to one mailbox-owner/account binding. Each folder has one current IMAP UIDVALIDITY generation. A message occurrence is identified by `(folder, generation, uid)`; the same Proton message appearing under multiple labels can have multiple rows. Internal SQLite row IDs are not public message references.

Types and constraints below are the declared SQL definitions. These are ordinary SQLite tables, not `STRICT` tables. Boolean fields use integer `0`/`1` in application writes; they have no SQL boolean `CHECK` constraint. Timestamps are integer Unix seconds. Nullable fields are identified explicitly. Columns have no declared defaults.

`documents.folder` and `sessions.folder` refer logically to `folders.name`, with the same `generation`. There are **no declared foreign keys**. The application deletes dependent documents and sessions in a transaction when a folder disappears or its UIDVALIDITY changes. `documents_fts.rowid` maps to `documents.id`; triggers maintain that relationship. Session UID lists are immutable snapshots, so they can retain UIDs of subsequently deleted messages until the session expires; live IMAP validation removes those candidates from returned pages.

## Account binding

`account_binding` contains exactly one row in a valid initialized database.

| Column | SQL type and constraints | Meaning |
|---|---|---|
| `singleton` | `INTEGER PRIMARY KEY CHECK(singleton = 1)` | The only permitted binding key. The constraint allows at most one row; startup additionally requires a row to exist. |
| `owner` | `TEXT NOT NULL` | Internal binding derived from the configured mailbox owner and the authoritative Proton account identity published by the helper. |

This binding is separate from authentication credentials and contains neither the SQLCipher key nor an MCP token. It is checked before adopting or migrating existing indexed content.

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

The two UID boundaries let newly arrived messages be indexed without restarting historical progress. They are UID range boundaries, not message counts: gaps in UIDs are normal.

## Searchable documents

`documents` stores decoded searchable text and extraction state. A unique constraint on **`(folder, generation, uid)`** prevents duplicate occurrences within one folder generation and supports upserts and UID-range lookups.

| Column | SQL type and constraints | Meaning |
|---|---|---|
| `id` | `INTEGER PRIMARY KEY` | Internal row ID used by FTS5; not `AUTOINCREMENT` and not a mail identifier. |
| `folder` | `TEXT NOT NULL` | Folder name, logically associated with `folders.name`. |
| `generation` | `INTEGER NOT NULL` | UIDVALIDITY to which this occurrence belongs. |
| `uid` | `INTEGER NOT NULL` | Message UID within that folder generation. |
| `subject` | `TEXT NOT NULL` | Decoded subject, or an empty string when absent. |
| `sender` | `TEXT NOT NULL` | Decoded sender, or an empty string when absent. |
| `recipients` | `TEXT NOT NULL` | Decoded recipient entries joined with spaces for indexing. |
| `body` | `TEXT NOT NULL` | Bounded decoded body text, including readable text extracted from HTML. |
| `truncated` | `INTEGER NOT NULL` | `1` when extraction was partial or a fetch/output limit was reached; otherwise `0`. |
| `failed` | `INTEGER NOT NULL` | `1` when the last extraction attempt failed; such rows are excluded from search results. |
| `failed_at` | `INTEGER`, nullable | Most recent failed attempt time, used for retry cooldown; cleared to `NULL` after successful extraction. |

A newly failed occurrence gets empty searchable fields. If a previously stored occurrence fails on a later attempt, its text may remain stored, but `failed = 1` excludes it from indexed searches. A successful upsert replaces the text and resets failure state. Attachment bytes, raw MIME messages, message flags and encryption keys are not stored in this table. Read/unread and other structured search filters are checked live against Bridge.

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

The baseline enables FTS5 `secure-delete`. Connection initialization also enables SQLite `secure_delete`; this does not promise erasure from filesystem snapshots or backups. The search joins FTS matches to `documents`, restricting folder, generation and `failed = 0`, and orders by descending UID.

FTS5 owns its shadow tables (`documents_fts_data`, `documents_fts_idx`, `documents_fts_docsize` and `documents_fts_config`). They hold engine-managed index blocks, segment lookup data, token counts and settings. Application code must update `documents` and let the triggers maintain FTS rather than editing shadow tables. SQLite also creates internal indexes for primary/unique constraints; there are no separately declared application indexes beyond those constraints and FTS5.

## Search snapshots

`sessions` holds bounded, short-lived indexed-search snapshots in the encrypted database.

| Column | SQL type and constraints | Meaning |
|---|---|---|
| `id` | `INTEGER PRIMARY KEY AUTOINCREMENT` | Internal snapshot identifier. SQLite tracks the sequence in its engine-owned `sqlite_sequence` table. |
| `folder` | `TEXT NOT NULL` | Folder searched. |
| `generation` | `INTEGER NOT NULL` | UIDVALIDITY captured for the snapshot. |
| `filter` | `TEXT NOT NULL` | Base64-encoded SHA-256 digest binding the text query and normalized structured filters. |
| `expires` | `INTEGER NOT NULL` | Absolute expiry time, calculated using `index.session_ttl_seconds`. |
| `uids` | `TEXT NOT NULL` | JSON array of matching UIDs, captured in descending order before live structured filtering. |

`index.max_results` bounds each UID list and `index.max_sessions` bounds concurrent stored snapshots. Expired snapshots are rejected and removed when new ones are created; consuming the final page also deletes its snapshot. All sessions are deleted on index open.

The signed client cursor contains the snapshot ID, offset, folder, generation and filter digest, plus a random identifier for the running index instance. That instance identifier exists only in memory and is renewed on each open. An old cursor therefore expires after restart, rebuild or backup restore, even when the new database reuses a snapshot ID. It is not a schema column or a persistent secret.

## Version history and migration metadata

`PRAGMA user_version` is SQLite database-header metadata, not an application table. `rusqlite_migration` updates it in the same transaction as the pending migrations. There is no separate migration-history or checksum table; ordered, immutable SQL files in source control define the versions.

| Stored version | Schema | Upgrade behavior |
|---|---|---|
| Legacy `user_version = 0`, `metadata.version = 1` | Original folders, documents, FTS/triggers and sessions, plus `metadata(owner TEXT NOT NULL, version INTEGER NOT NULL)`. | Validate the expected application schema and exactly one matching owner/version row, then atomically apply the idempotent baseline and migration 2. |
| `user_version = 1` | The same baseline, now explicitly versioned. | Validate the baseline and owner, then apply migration 2. |
| `user_version = 2` | The tables described above; `metadata` has been removed. | Validate current schema/account, clear sessions and resume indexing. |

Migration 2 creates `account_binding`, copies the verified owner into its singleton row, then drops `metadata`. It does not alter documents, FTS content or folder checkpoints. A new or verified-empty version-zero database runs both migrations and binds the account inside the same transaction. Unknown nonempty schemas and newer versions are rejected; automatic downgrades and automatic cache deletion are not supported.

For operations, follow [schema upgrades](search-index.md#schema-upgrades) and [recovery/rebuild](search-index.md#recovery). For adding a version, follow [migration development](development.md#index-schema-migrations).

[Documentation index](README.md) · [Full-text search index](search-index.md)
