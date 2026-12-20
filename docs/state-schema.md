# Operational state database

MCP opens one encrypted `state.db` when either [sending](mail-writes.md#sending-and-durable-receipts) or [events](mcp-events.md) is enabled. Both features share one SQLCipher connection and a process lock. With both features off, MCP leaves the database and key untouched. The [search index](index-schema.md) has its own key, schema and explicit rebuild procedure.

## Files and ownership

| Deployment | Database | Encryption key |
|---|---|---|
| Compose | `/var/lib/proton-mcp/sends/state.db` | `/etc/proton-mcp/state-key` |
| Kubernetes | `/var/lib/proton-mcp/sends/data/state.db` | `/etc/proton-mcp/data/state-key` |
| Standalone | `<state_directory>/sends/state.db` | `<state_directory>/keys/state-key` |

Managed deployments keep `state.db` on the existing `send-receipts` volume and its 32-byte encryption key on `guided-keys`. Only MCP mounts both. The state directory must be private to the MCP user (0700), with owner-only files (0600). Keep the matching reference key too. It authenticates mail references and the digests used for send retries.

## Upgrading

1. Stop the old MCP writer and back up the state and key volumes together. Keep the same mounts. Allow free space for a staging copy, imported rows and a rollback journal.
2. Remove `max_receipts` from `[write]` if present. The strict TOML parser rejects removed settings.
3. Start the new version. On first activation of either feature, MCP imports **both** sources if present, even when only one feature is enabled. It copies the encrypted version 1 event database under its writer lock, retains its encryption key as `state-key`, and streams the JSON receipts into the same migration transaction. A new installation generates a random key.
4. Verify startup, the [receipt count](observability.md#signal-catalog) and any expected subscriptions. The original `events/events.db`, `events-key` and `receipts.json` remain private pre-upgrade snapshots. They receive no new writes. Protect them as backups, particularly the unencrypted JSON file. Never run the old writer against these volumes after upgrading.

The [migration runner](../src/storage/migrations.rs) uses `rusqlite_migration` and SQLite `user_version`. It validates the existing schema and account before upgrading. [Version 1](../src/storage/migrations/001_events.sql) establishes the event tables and account binding. [Version 2](../src/storage/migrations/002_send_receipts.sql) adds send receipts. New rows, schema changes and the version commit together. A failed import rolls back and stops startup. Fix the source or storage issue and retry. A completed upgrade never reimports stale files.

On first initialization MCP publishes the validated database before finalizing its key. If interrupted between these steps, startup validates the database with `state-key.pending` and finishes the operation. Leave the pending file in place. A missing database with a finalized key, missing matching key, wrong account, unexpected schema or newer version stops startup. There is no automatic downgrade or reset.

## Tables

| Table | Columns and constraints |
|---|---|
| `account_binding` | Single checked primary key `singleton = 1` and `owner`. Managed installations bind the configured owner to the published Proton account. Standalone uses the configured owner. |
| `send_receipts` | Primary key `idempotency_key`, keyed request `digest` and `outcome` (`pending`, `accepted`, `rejected` or `unknown`). Rows never expire. |
| `subscriptions` | Autoincrement `seq` identifies this creation. Unique `id` is the stable client identity for `mail.received`. `principal` binds to the active authentication policy. `arguments` stores the canonical filters. |
| `subscriptions` delivery fields | Verified `url`, decoded signing `secret`, nullable `previous` secret and `rotation_until`, last verification time `verified` and grant deadline `expires`. |
| `checkpoints` | `subscription` is the primary key referencing `subscriptions.seq`. `folder` is the IMAP name, `generation` is UIDVALIDITY and `next_uid` is the first unexamined UID. Both numbers are positive. |
| `outbox` | Primary key `id` is the event ID. Each `subscription`, `generation`, `uid` triple is unique. `body` holds the serialized event. `attempts` counts scheduled retries and `due` is indexed for delivery. |

Event timestamps use Unix milliseconds. Each subscription has one checkpoint and zero or more queued deliveries. Removing a subscription cascades to both tables. Recreating the same rule gets a new sequence so an older scan cannot populate it. A temporary in-memory `live` table tracks recent successful scans. It never survives restart.

## Capacity and recovery

Monitor free disk space. Send receipts have no count limit, and a full filesystem can interrupt both features. Free space or expand the volume. Never delete the database to recover an index or clear event backlog.

For recovery, stop MCP and restore a consistent database and key set. A stale backup lacks newer send attempts and can replay acknowledged events. Keep sending disabled until you reconcile any attempts since the backup. If both volumes are lost, MCP cannot distinguish that loss from a new installation.

### Event delivery limits

- Up to 32 subscriptions and 4,096 pending events. Subscription cleanup never removes send receipts.
- Each batch commits queue inserts and checkpoint changes together. A full queue retains the first unqueued matching UID for a future pass. A failed transaction leaves both unchanged.
- The delivery worker removes acknowledged events. Connection failures, HTTP 408, 429 and 5xx retry up to eight attempts total with exponential backoff. Numeric Retry-After delays are capped at one hour. Retries reuse the exact body and event ID with a fresh signature.
- HTTP 410 removes the subscription. Other permanent failures, including HTTP 413, drop that delivery and increment a failure counter. Oversized bodies above 256 KiB are rejected. There is no dead-letter archive.
- Expiration removes the subscription and pending work. A static token change or OAuth issuer, subject or resource change invalidates previous grants when the enabled service starts. A different Proton account fails the database binding check.

[Documentation index](README.md) · [Monitoring setup](mcp-events.md) · [Observability](observability.md)
