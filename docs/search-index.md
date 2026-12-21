# Full-text search index

[Observability](observability.md#signal-catalog) exports cached coverage, database capacity and synchronization timestamps. Scrapes never query SQLite or Bridge. Background metrics use `workload="index"`; traces summarize cycles without per-message spans or query/SQL text.

The background indexer runs inside `proton-mcp`. Bridge remains the source of mailbox data. The index is an encrypted, rebuildable cache for every `mail_search` request.

## Component flow

The worker builds the cache in the background. Each indexed search queries that cache, then checks candidates against live Bridge state before returning results.

```mermaid
flowchart LR
    Bridge["Proton Mail Bridge"]
    subgraph MCP["MCP server"]
        Worker["Index worker"]
        Search["Indexed mail_search"]
    end
    DB[("Encrypted search cache")]
    Status[("Sanitized progress")]
    UI["Account dashboard"]
    Worker -->|Read-only IMAP| Bridge
    Worker -->|Text and checkpoints| DB
    Search -->|Query and snapshots| DB
    Search -->|Live candidate validation| Bridge
    Worker -->|Publish counts and timestamps| Status
    Status -->|Read progress| UI
```

## Storage and access

Indexing starts after the Bridge helper publishes the authoritative account identity. The MCP listener requires an open account-bound index.

SQLCipher encrypts SQLite FTS5 data with a randomly generated 32-byte key stored on a [separate volume](configuration.md#application-owned-settings). An account-binding record ties the cache to the configured mailbox owner and the published Proton account identity.

Startup verifies the key, account and current schema. Without an explicit rebuild request, a nonempty database with an unsupported schema is rejected. Error messages omit database content and search terms.

Both deployment platforms give only MCP access to the search database and its encryption key. The dashboard has read-only access to a separate sanitized progress snapshot. The tunnel receives only its own secrets. Temporary SQL data stays in memory; rollback journaling avoids an unbounded WAL. The configured database page budget bounds the main database; filesystem headroom is still required for journals, initialization and rebuilding.

Each indexed record belongs to a folder, UIDVALIDITY and UID. Folder occurrences are kept independently, so Proton labels may duplicate indexed content. The Message-ID header is not used as a unique identity. The index stores IMAP internal dates, decoded subject, sender, recipients and bounded body text. Attachment payloads are not indexed.

## Database location and contents

With the example configuration, Compose stores index state in these named volumes:

| State | Container path | Compose volume | Default Docker volume name |
|---|---|---|---|
| Encrypted database | `/var/lib/proton-mcp/index/search.db` | `mail-index` | `proton-mcp_mail-index` |
| Encryption key | `/etc/proton-mcp/index-key` | `guided-keys` | `proton-mcp_guided-keys` |
| Sanitized dashboard status | `/run/index-status/status.json` | `index-status` | `proton-mcp_index-status` |

The Compose project name (`proton-mcp` by default) determines the Docker volume prefix. Keep the name consistent to reuse the same volumes. The files survive container recreation and `docker compose down` without `-v`.

For the default project name, locate the Docker-managed database directory without reading mail or keys:

```sh
docker volume inspect proton-mcp_mail-index --format '{{ .Mountpoint }}'
```

The reported path belongs to the Docker daemon's filesystem, which may be inside a VM. Adjacent `search.db.lock` and temporary rollback-journal files coordinate access and transactions. `search.db.generation` stores the applied rebuild generation as a bounded decimal integer, separately from the encrypted database. Only MCP mounts the database and key; the dashboard mounts the separate status volume read-only. An ordinary SQLite client cannot read the encrypted database without SQLCipher and the matching key.

The database contains these application objects:

| Object | Purpose |
|---|---|
| `account_binding` | The single mailbox-owner/account binding, independent of schema versioning. |
| `index_content` | Content version used to decide whether historical mail needs re-extraction. |
| `folders` | Folder generations, expected counts, historical and arrival checkpoints, last completed scan time. |
| `documents` | Decoded searchable fields and truncated/failed extraction state, keyed by folder, generation and UID. |
| `documents_fts` | FTS5 search structures maintained by insert/update/delete triggers. |
| `sessions` | Bounded, expiring search snapshots; cleared on MCP restart. |
| `PRAGMA user_version` | The current schema identifier, set atomically during initialization. |

See [Index database schema](index-schema.md) for every application column, key and constraint, the logical relationships, FTS5 structures/triggers and current schema version.

This is a derived search cache of mail exposed by Bridge. It is not a mailbox archive: deleted messages are eventually removed during reconciliation. Bridge's session, keychain and encrypted mail cache remain separately owned by `bridge-home`.

## Synchronization and coverage

The worker lists selectable folders, verifies their generations and issues `UID FETCH` for UID and INTERNALDATE over bounded ranges. It captures dates independently of MIME extraction. Messages whose text fails extraction remain eligible for browsing and structured filters. A separate arrival boundary prioritizes newly arrived mail while older history is still being indexed. It reads through the existing verified STARTTLS connection and uses `EXAMINE`, UID operations and `BODY.PEEK`, preserving unread status.

Successfully processed content and scan checkpoints survive normal restarts. New messages and deletions are reconciled on later passes. Folder-generation changes invalidate the old records. Failed enumeration never authorizes deleting a whole folder's content. Read/unread flags are checked live during search rather than cached.

Index extraction has its own `fetch_bytes` and `output_bytes` budgets. It decodes MIME transfer encodings and character sets, selects a representation from multipart alternatives and extracts readable HTML without fetching remote resources. Reads and indexing collapse repeated invisible HTML padding before applying their decoded byte limits. Oversized messages are marked truncated; failures are counted and retried.

Repeated failures, including message-fetch timeouts, stop the current batch after `max_consecutive_failures`, allowing a later retry. Successful header recovery counts as progress and does not stop the batch. Indexing releases the shared write lock between bounded operations and individual message fetches so queued writes can proceed during a backfill.

### Diagnosing failed entries

After `header_response` or `structure_missing`, the worker tries [a separate bounded header fetch](mail-adapter.md#bridge-bodystructure-compatibility). A recovered occurrence contributes to `header_only` and is searchable by subject, sender and recipients. Its body is empty and attachment status is unknown. An occurrence without usable headers counts as `failed` and remains available to live structured searches. A message in several folders can contribute several occurrences.

Both groups become eligible for full extraction on the next scan of their UID range after 5 minutes, 30 minutes, 2 hours and then every 24 hours. Retry timing survives restarts. A changed Bridge version in the published mailbox snapshot makes previous failures eligible at the next scan and restarts the schedule. A missing version leaves the time-based policy in place. A later transient failure preserves recovered headers. Complete extraction clears the retry state. Neither retry timing nor coverage thresholds are operator settings.

MCP emits one JSON warning per reason at the end of each affected batch, including batches that stop early. Filter MCP logs for `event="index_extraction_failure"`. The `outcome` identifies the stage or condition and `result_count` counts failed full extraction attempts in that batch, including successful header recoveries. Retries can count again. These events cover attempts since deployment, so older failures only appear if they fail again. A cycle can still finish successfully with isolated failures.

| Outcome | Meaning |
|---|---|
| `deadline` | Read deadline expired, including time waiting for locks or a mail permit. |
| `connect`, `examine` | Bridge connection, TLS or login failed, or folder examination failed. |
| `header_response`, `part_response` | IMAP response processing failed during the header and structure fetch or a text part fetch. Includes parser, buffer and unclassified I/O errors of kind `Other`. |
| `fetch_io`, `fetch_rejected`, `fetch_other` | The IMAP client reported an I/O or connection failure, a rejected command, or another fetch error. |
| `wire_line_limit`, `wire_depth_limit` | An IMAP protocol line exceeded 64 KiB or nesting exceeded 64 levels. |
| `wire_literal_limit`, `wire_bytes_limit` | A declared literal exceeded the remaining transfer budget or the session exhausted its byte budget. |
| `wire_framing`, `wire_incomplete` | Invalid response framing or end of stream inside a line or literal. |
| `message_missing` | The fetch returned no matching UID. |
| `header_missing`, `structure_missing`, `mime_header_missing`, `body_missing` | A matching response lacked the requested data. |
| `header_limit`, `part_limit` | Returned header or part exceeded the requested byte limit. |
| `mime_structure_limit`, `text_decode` | MIME traversal exceeded its bounds or the selected part could not be decoded as text. |

The [optional metrics](observability.md#signal-catalog) count the same attempts. Neither signal includes message or folder identifiers, content or raw errors. Storage, stale generation and index availability errors follow their separate existing paths.

Repeated `header_response` or `structure_missing` warnings can indicate [malformed Bridge BODYSTRUCTURE responses](mail-adapter.md#bridge-bodystructure-compatibility). The codes identify the failed stage, not the exact syntax error. Check Bridge compatibility before rebuilding. Bridge can cache serialized structures, so rebuilding the MCP index may reproduce the failure and lose previously indexed text. Leave `index.rebuild_generation` unchanged. The worker retries failed entries automatically.

### Reconciliation and status

IMAP mutations queue affected folders for a priority refresh after the write
lock releases. This also covers partial or uncertain mutations. Accepted SMTP
submissions queue Sent. The worker coalesces requests for up to 64 distinct
folders, checks between folders and wakes during its normal polling delay.
Overflow, indirect views and delayed Bridge changes use regular reconciliation.
Search remains eventually consistent. Use returned references for immediate
verification and start a fresh search to see new matches.

Local writes mark affected folders for reconciliation without dropping cached
text, historical/arrival checkpoints or existing search snapshots. Before the
mutation, a process-local revision invalidates the current worker pass; its
remaining database operations reject stale work, including queued blocking
operations. The next cycle resumes committed progress. Candidate validation
against Bridge excludes removed occurrences while bounded reconciliation catches
up; new UIDs are prioritized by the separate arrival scan. No database schema
change or cache rebuild is required for this coordination.

Search responses include `index.sync_state` for synchronization and `index.state` for compatibility. A completed scan can be `synchronized` while `state` is `partial`. The latter remains `ready` only for complete coverage. In-progress scans report `indexing`. Storage exhaustion reports `storage_full`. Dashboard status also reports `degraded` for failed cycles and `stale` for expired status files.

The dashboard calculates full-text coverage as `(indexed - truncated) / (indexed + header_only + failed + pending)`, rounding down to two decimal places. It shows counts without a percentage when the denominator is zero. `indexed` includes truncated entries and excludes header-only entries. `updated_at` and `last_synced_at` describe freshness. The `storage` object contains `database_bytes` (allocated main-database bytes, including reusable pages), `max_database_bytes` (the configured limit) and `full` (a storage-full error has occurred in this process). Timestamps are Unix seconds. The dashboard shows an aggregate status snapshot with the same fields, independently of Bridge synchronization.

Status publication has its own serialized blocking writer. Coverage is captured
under the database mutex, then filesystem creation, sync and rename run after
releasing it. Status-storage waits and failures do not hold up database operations;
publication errors do not abort indexing batches. A cancelled publisher retains
the exclusive process lock until its filesystem work finishes, so an offline
rebuild cannot race a late status write.

Progress writes are throttled by `status_interval_seconds`. Each cycle publishes its final status immediately. `ready` describes a completed local scan; it does not prove that Bridge itself has finished synchronizing all Proton history. Changes after the last scan become visible after reconciliation.

A successful empty search or absent `next_cursor` describes the indexed search snapshot only. Pending, failed, header-only or truncated mail may still contain matching body text. A stale dashboard status is displayed as unknown rather than healthy.

## Search and pagination

Every search covers one folder, defaulting to Inbox. MCP validates the folder generation, message existence and live header and flag filters against Bridge on each page. It returns authenticated message references and live headers. Missing dates sort last and ties use descending UID.

For sender and subject filters, the server compares cached headers within each batch before submitting UIDs to Bridge. Failed, missing or truncated cache entries remain candidates for live verification. Empty batches advance the cursor without a UID search. For surviving candidates, Bridge checks existence, date, recipient and unread filters. MCP repeats the sender and subject checks against the live decoded headers before returning a hit. A text query still requires an indexed text match.

Without `query`, `received_desc` orders messages by IMAP internal date. The snapshot captures the original maximum UID and the largest assigned document ID. A composite index lets each page resume below its last examined date and UID, without copying the folder into the session or scanning earlier pages.

With `query`, ordinary words combine with AND and double quotes group a phrase. Unicode matching ignores case and diacritics. User text is quoted into a controlled FTS expression. The default `relevance` order uses FTS5 BM25 with weights 8 for subject, 2 each for sender and recipients, and 1 for body. Tied scores use `received_desc`. Clients can request `received_desc` directly. The snapshot retains at most 10,000 ordered UIDs before live filters. A larger match set produces `search_too_broad`. Narrow the text query itself. Only text searches provide snippets. MCP extracts them after live validation and header retrieval, using a matching body passage or the start of the body for a header match. Each snippet is capped at 512 UTF-8 bytes.

Every result includes live unread and starred flags from the same IMAP fetch as its headers. The indexer records whether a MIME attachment exists during its bounded structure traversal. Search reads this cached indicator for each live batch without fetching attachment bodies. The optional `has_attachments` filter runs before snippet extraction. Both boolean values skip unknowns and report the number skipped in `attachment_unknown_skipped` on affected pages. Skipped candidates advance the cursor and count against the existing scan budget. Failed and header-only extractions return `has_attachments: null`.

The result limit defaults to 10 and accepts 1 through 50. To fill a page, MCP checks up to eight batches of candidates in one Bridge session. Each batch contains up to 512 UIDs without `query` or 64 UIDs with `query`. This bounds each request to 4,096 or 512 candidate checks respectively, regardless of the requested result count. MCP stops when the page fills, the snapshot runs out or the batch budget is spent. The cursor resumes before the first matching candidate that did not fit. If a message disappears before its header arrives, MCP uses any remaining batches to fill the gap.

The first page saves folder coverage with the encrypted snapshot. MCP compares live message count and UID boundary with the last indexed values so a detected gap reports indexing in progress. Counts are estimates during reconciliation. A later storage-full error still appears on a continuation. Read `last_synced_at` to assess scan freshness. New arrivals and newly indexed matches require a fresh search.

The cursor authenticates the account, folder generation, query, filters, effective sort, snapshot position and running index instance. Sessions expire after five minutes and at restart. Starting a new search at capacity evicts the oldest of 32 snapshots. Repeat an expired search. An empty page can still have a continuation if candidates were deleted or filtered out.

Bridge must be reachable for every indexed search page. There is no automatic fallback to Bridge's raw-byte text search and no offline cached-mail mode.

## Parameters

Only `rebuild_generation` and `max_database_bytes` are operator settings under `[index]`. Paths, polling, batching, extraction budgets, query bounds, snapshot lifetime and queue limits are internal policy. The internal `IndexConfig` and `MailLimits` types own the bounds described on this page; their field names are not TOML options.

## Storage capacity

`index.max_database_bytes` defaults to 1 GiB and bounds the main database in whole SQLCipher pages, rounded down. FTS structures and search snapshots share this budget. Journals and other files need additional filesystem space. The dashboard displays allocated bytes against the configured limit; this is not a measurement of free filesystem space.

A write that cannot grow the database fails with `index_storage_full`. SQLite uses the same full error for the configured page limit and exhausted filesystem capacity, so the message describes both possibilities. MCP logs a sanitized warning with the configured limit and publishes `state = "storage_full"` with `storage.full = true`. Successful search responses also carry the storage information. The condition remains visible until MCP restarts; successful reads or progress updates cannot hide it. If a full filesystem prevents status publication, the dashboard eventually reports stale or unavailable status instead.

Already committed content is retained; no eviction or automatic rebuild occurs. The worker retries on later cycles. Searches can fail too because their snapshots require database writes. Live read tools continue to use Bridge. The failed-message count describes extraction failures, not capacity failures.

Increase `index.max_database_bytes` and recreate MCP, or free filesystem space and restart it. Indexing resumes existing checkpoints without a rebuild or generation increment. Rebuilding with the same extraction settings and size budget can hit the same limit again. A configured limit smaller than the existing database fails startup with explicit guidance; it never shrinks the cache. Kubernetes PVC capacity must also leave room for the database and journals.

## Schema and rebuilds

The binary embeds the [base schema](../src/index/schema.sql) and applies the attachment column and [coverage migration](../src/index/coverage.sql) in [schema.rs](../src/index/schema.rs). SQLite's `PRAGMA user_version` identifies schema version **6**; the separate `account_binding` table stores the mailbox identity. These are implementation details, not operator settings.

Fresh databases receive their schema, account binding and version in one transaction. An empty version-zero file left by interrupted initialization can retry. Initialization uses the unlocked SQLCipher connection under the exclusive writer lock and shares the internal operation deadline and configured database page budget. Failure rolls back the transaction and stops startup.

Existing databases must match a supported version, its exact table/trigger definitions and account binding before any persistent settings or search sessions change. MCP upgrades compatible indexes in place. It checks the stored content version independently of the schema. An older content version triggers one full cache rebuild under the writer lock. Missing, invalid or newer content metadata in schema 6 stops startup.

On the first upgrade from schemas 3–5, MCP checks for successfully extracted messages missing attachment flags. Schema 3 lacks the column entirely. Schemas 4 and 5 may contain unknown flags from a previous migration. Any such message triggers a rebuild. Failed and header-only rows alone never trigger it. Already corrected caches retain their checkpoints.

The new cache records the current content version before background indexing begins. Restarts resume progress. Search may return `index_unavailable` or incomplete results while coverage recovers. Watch the dashboard and repeat searches with fresh cursors. Automatic rebuilds leave the operator generation, Bridge state, keys, receipts and event subscriptions intact.

A rollback to an older binary requires a compatible backup or an explicit rebuild of the search cache. Normal restarts reuse indexed content and folder checkpoints and expire indexed search cursors. Without an explicit rebuild request, a wrong key/account, unsupported schema or malformed database fails closed; the server never infers permission to delete or convert the cache from an error.

Keep the version 3 base schema stable for in-place upgrades. Explicitly rebuild an incompatible disposable cache using the [recovery procedure](#recovery). Preserve Bridge state, persistent keys and send receipts. [Schema development](development.md#index-schema)

```mermaid
flowchart LR
    Lock["Acquire exclusive index lock"] --> Generation["Compare rebuild generation"]
    Generation -->|Same generation| Open["Unlock encrypted database"]
    Generation -->|Higher generation: explicit request| Reset["Remove only derived cache"]
    Generation -->|Lower generation| Reject["Reject stale configuration"]
    Reset --> Open
    Open --> Validate["Validate schema and account"]
    Validate -->|Compatible content| Ready["Apply migrations, expire snapshots and serve"]
    Validate -->|Outdated content| Reset
    Validate -->|Empty database| Create["Create schema, binding and version atomically"]
    Validate -->|Unsupported schema, wrong account or corruption| Stop["Stop MCP startup; retain state"]
    Create -->|Commit| Record["Persist applied generation before indexing"]
    Record --> Ready
    Create -->|Failure: roll back| Stop
```

Check startup failures with `docker compose logs --tail 100 proton-mcp`. The automatic rebuild log reports the previous and current content versions.

### Rebuild generation

`[index].rebuild_generation` is an operator-controlled unsigned integer, default `0`. Increment it in TOML to request one cache reset on the next start. It is independent of the schema version, which remains owned by the binary. Other configuration changes never implicitly reset the cache.

MCP compares the requested generation with `search.db.generation` under the exclusive index lock. A missing marker means generation zero. An equal value reuses the cache; a higher value removes the derived database, SQLite sidecars and status, then initializes the current schema. A lower value rejects startup without changing the cache. Never decrease the generation.

The applied generation is atomically persisted and synced after successful database initialization, before background indexing starts. Interrupted initialization leaves the request pending; restarting during backfill retains progress. The marker is separate so an explicit increment works even when the database is corrupt or has an incompatible schema. A malformed/unreadable generation marker fails closed and must be restored separately. The existing encryption key must remain valid; a missing or malformed key is not repaired by incrementing the generation.

The offline `index-rebuild` command remains available and retains the generation marker. Both paths preserve Bridge state, encryption/reference keys, tokens and send receipts.

## Recovery

A normal restart resumes indexed content and folder scan checkpoints. Indexed search cursors expire across restart. A runtime indexing failure reports degraded status; ordinary mail tools continue to use Bridge.

| Situation | Flow |
|---|---|
| Current schema | Normal restarts retain cached content and scan checkpoints. |
| Initialization exceeds the time or storage budget | Schema creation rolls back. Correct the resource limit or available disk space and restart MCP. |
| Different schema | Explicitly rebuild the disposable cache or restore a database matching the selected release. |
| Key/account mismatch or malformed schema | Restore matching state or explicitly discard the derived cache with a rebuild. A rebuild preserves the existing key, so an invalid key file must be repaired separately. |
| Re-extract existing mail or discard a damaged cache | Increment the rebuild generation and recreate MCP; allow coverage to refill. |
| Storage full | Increase the database limit or free disk space, then restart MCP; retain the generation and existing cache. |

For Compose, increment `rebuild_generation` in `[index]` in `deploy/config.toml`, then run from `deploy/`:

```sh
docker compose up -d --no-deps --force-recreate proton-mcp
```

This also recovers a cache that prevented MCP startup. Leave Bridge running. For Kubernetes, use the [configuration rollout procedure](deployment-kubernetes.md#rebuild-the-index).

Alternatively, the offline command remains available. For Docker, stop MCP first and run from `deploy/`:

```sh
docker compose stop proton-mcp
docker compose run --rm --no-deps proton-mcp index-rebuild --config /run/mcp-config.toml
docker compose up -d proton-mcp
```

The rebuild command acquires the exclusive index lock and refuses to run while another writer holds it. It removes only the database, its `-journal`/`-wal`/`-shm` sidecars and the sanitized status file. It retains the lock file, applied generation and encryption key, and does not touch Proton mail, Bridge's cache, the MCP token or reference key. Do not remove the whole `guided-keys` volume: it also stores the reference key and any static MCP token.

The next MCP start creates the current schema and begins indexing from Bridge. The service can answer ordinary mail calls while history is being indexed; searches initially return incomplete coverage or `index_unavailable` until their folder is prepared. Check progress in the dashboard and start fresh searches as coverage grows. Rebuild invalidates all indexed search cursors; message references remain governed by their account, folder generation and UID.

Without an explicit rebuild request, corruption detected during startup, key/account mismatches and unsupported schemas stop MCP and require operator recovery; the database is never silently replaced. Startup does not scan every data or FTS page, so corruption first encountered later can instead cause `index_unavailable` or a degraded worker status.

A different Proton account uses a new deployment with separate state.

## Verification

Synthetic database and IMAP tests cover encryption/account binding, atomic schema initialization and rollback, rejection of unsupported schemas, controlled query syntax, MIME extraction, coverage, storage-full reporting/recovery, automatic content upgrades, one-time generation resets and search pagination. The full Rust suite and deployment checker validate local contracts. Live Bridge synchronization, cold restart, performance and hosted-client compatibility require an explicitly provisioned test account. Follow the [deployment acceptance test](deployment-compose.md#cold-restart-test).

[Documentation index](README.md) · [Mail tools](mail-tools.md) · [Mail adapter](mail-adapter.md)

## Writes and development schema policy

Authorized content and location writes mark affected folders for reconciliation
before mutation while excluding concurrent index operations and indexed searches.
They preserve cached documents, historical/arrival checkpoints and candidate
snapshots. A worker revision prevents older extraction results or checkpoint
updates from committing after a write. Read-state changes preserve the cache
because Seen is checked live; star changes mark the Starred view for reconciliation.
The next worker pass resumes retained progress, prioritizes new UIDs and removes
absent occurrences through bounded reconciliation. Searches always validate
candidates against Bridge and include lock waits in their mail deadline.
These write tools use the current schema. Durable send receipts are separate and
must survive an index rebuild.

Follow the [schema development guidance](development.md#index-schema) when changing extraction or storage.
