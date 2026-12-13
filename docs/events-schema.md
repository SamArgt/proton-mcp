# Event database schema

[MCP Events](mcp-events.md) uses an independent SQLCipher database with SQLite `user_version = 1`. The [embedded schema](../src/events/schema.sql) defines the durable tables. All persisted times below are Unix milliseconds.

## Files and ownership

| File | Compose | Kubernetes |
|---|---|---|
| Database | `/var/lib/proton-mcp/sends/events/events.db` | `/var/lib/proton-mcp/sends/data/events/events.db` |
| Key | `/etc/proton-mcp/events-key` | `/etc/proton-mcp/data/events-key` |

The private `events/` directory shares the durable `send-receipts` volume. Receipt files are separate. The independent random 32-byte key is stored as hexadecimal in `guided-keys`. Keep both volumes across upgrades. Neither the dashboard nor the tunnel client receives the event database. Search index rebuilds leave it intact.

An exclusive process lock protects the database. Startup checks permissions, SQLCipher availability, schema definitions, version and published account binding. If validation fails, restore the matching database and key. Never delete the shared volumes to recover event state.

## Tables

| Table | Columns and constraints |
|---|---|
| `account_binding` | Single checked primary key `singleton = 1` and `owner`, a digest binding the configured owner to the published Proton account. |
| `subscriptions` | Autoincrement `seq` identifies this creation. Unique `id` is the stable client identity for `mail.received`. `principal` binds to the active authentication policy. `arguments` stores the canonical filters. |
| `subscriptions` delivery fields | Verified `url`, decoded signing `secret`, nullable `previous` secret and `rotation_until`, last verification time `verified` and grant deadline `expires`. |
| `checkpoints` | `subscription` is the primary key referencing `subscriptions.seq`. `folder` is the IMAP name, `generation` is UIDVALIDITY and `next_uid` is the first unexamined UID. Both numbers are positive. |
| `outbox` | Primary key `id` is the event ID. Each `subscription`, `generation`, `uid` triple is unique. `body` holds the serialized event. `attempts` counts scheduled retries and `due` is indexed for delivery. |

Each subscription has one checkpoint and zero or more queued deliveries. Removing a subscription cascades to both tables. Recreating the same rule gets a new sequence so an older scan cannot populate it. A temporary in-memory `live` table tracks recent successful scans. It never survives restart.

## Capacity and recovery

- Up to 32 subscriptions and 4,096 pending events. The database is capped at 32,768 pages. Allow space for the rollback journal and send receipts on the same volume.
- Each batch commits queue inserts and checkpoint changes together. A full queue retains the first unqueued matching UID for a future pass. A failed transaction leaves both unchanged.
- The delivery worker removes acknowledged events. Connection failures, HTTP 408, 429 and 5xx retry up to eight attempts total with exponential backoff. Numeric Retry-After delays are capped at one hour. Retries reuse the exact body and event ID with a fresh signature.
- HTTP 410 removes the subscription. Other permanent failures, including HTTP 413, drop that delivery and increment a failure counter. Oversized bodies above 256 KiB are rejected. There is no dead-letter archive.
- Expiration removes the subscription and pending work. A static token change or OAuth issuer, subject or resource change invalidates previous grants when the enabled service starts. A different Proton account fails the database binding check.

[Documentation index](README.md) · [Monitoring setup](mcp-events.md) · [Observability](observability.md)
