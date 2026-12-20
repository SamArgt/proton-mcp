CREATE TABLE account_binding (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    owner TEXT NOT NULL
) STRICT;

CREATE TABLE subscriptions (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    url TEXT NOT NULL,
    secret BLOB NOT NULL,
    previous BLOB,
    rotation_until INTEGER,
    arguments TEXT NOT NULL,
    verified INTEGER NOT NULL,
    expires INTEGER NOT NULL,
    principal TEXT NOT NULL
) STRICT;

CREATE TABLE checkpoints (
    subscription INTEGER PRIMARY KEY REFERENCES subscriptions(seq) ON DELETE CASCADE,
    folder TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK(generation>0),
    next_uid INTEGER NOT NULL CHECK(next_uid>0)
) STRICT;

CREATE TABLE outbox (
    id TEXT PRIMARY KEY,
    subscription INTEGER NOT NULL REFERENCES subscriptions(seq) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    uid INTEGER NOT NULL,
    body BLOB NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    due INTEGER NOT NULL,
    UNIQUE(subscription,generation,uid)
) STRICT;
CREATE INDEX ready ON outbox(due);

CREATE TABLE send_receipts (
    idempotency_key TEXT PRIMARY KEY CHECK (
        length(idempotency_key) BETWEEN 16 AND 128
        AND idempotency_key NOT GLOB '*[^a-zA-Z0-9_-]*'
    ),
    digest TEXT NOT NULL CHECK (length(digest) = 64 AND digest NOT GLOB '*[^0-9a-f]*'),
    outcome TEXT NOT NULL CHECK (outcome IN ('pending', 'accepted', 'rejected', 'unknown'))
) STRICT, WITHOUT ROWID;
