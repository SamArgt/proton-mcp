-- Schema version now belongs exclusively to PRAGMA user_version.
-- Keep the authenticated owner separately, with at most one binding.
CREATE TABLE account_binding (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    owner TEXT NOT NULL
);
INSERT INTO account_binding(singleton, owner) SELECT 1, owner FROM metadata;
DROP TABLE metadata;
