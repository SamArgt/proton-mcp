CREATE TABLE send_receipts (
    idempotency_key TEXT PRIMARY KEY CHECK (
        length(idempotency_key) BETWEEN 16 AND 128
        AND idempotency_key NOT GLOB '*[^a-zA-Z0-9_-]*'
    ),
    digest TEXT NOT NULL CHECK (length(digest) = 64 AND digest NOT GLOB '*[^0-9a-f]*'),
    outcome TEXT NOT NULL CHECK (outcome IN ('pending', 'accepted', 'rejected', 'unknown'))
) STRICT, WITHOUT ROWID;
