-- Immutable baseline matching the original encrypted index (metadata.version = 1).
-- IF NOT EXISTS permits atomic adoption after the legacy schema is validated.
CREATE TABLE IF NOT EXISTS metadata (
    owner TEXT NOT NULL, version INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS folders (
    name TEXT PRIMARY KEY, generation INTEGER NOT NULL, next_uid INTEGER NOT NULL,
    expected INTEGER NOT NULL, last_synced INTEGER, upper_uid INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS documents (
    id INTEGER PRIMARY KEY, folder TEXT NOT NULL, generation INTEGER NOT NULL,
    uid INTEGER NOT NULL, subject TEXT NOT NULL, sender TEXT NOT NULL,
    recipients TEXT NOT NULL, body TEXT NOT NULL, truncated INTEGER NOT NULL,
    failed INTEGER NOT NULL, failed_at INTEGER, UNIQUE(folder, generation, uid)
);
CREATE VIRTUAL TABLE IF NOT EXISTS documents_fts USING fts5(
    subject,sender,recipients,body,content='documents',content_rowid='id',
    tokenize='unicode61 remove_diacritics 2'
);
CREATE TRIGGER IF NOT EXISTS documents_ai AFTER INSERT ON documents BEGIN
    INSERT INTO documents_fts(rowid,subject,sender,recipients,body)
    VALUES(new.id,new.subject,new.sender,new.recipients,new.body);
END;
CREATE TRIGGER IF NOT EXISTS documents_ad AFTER DELETE ON documents BEGIN
    INSERT INTO documents_fts(documents_fts,rowid,subject,sender,recipients,body)
    VALUES('delete',old.id,old.subject,old.sender,old.recipients,old.body);
END;
CREATE TRIGGER IF NOT EXISTS documents_au AFTER UPDATE ON documents BEGIN
    INSERT INTO documents_fts(documents_fts,rowid,subject,sender,recipients,body)
    VALUES('delete',old.id,old.subject,old.sender,old.recipients,old.body);
    INSERT INTO documents_fts(rowid,subject,sender,recipients,body)
    VALUES(new.id,new.subject,new.sender,new.recipients,new.body);
END;
CREATE TABLE IF NOT EXISTS sessions (
    id INTEGER PRIMARY KEY AUTOINCREMENT, folder TEXT NOT NULL,
    generation INTEGER NOT NULL, filter TEXT NOT NULL, expires INTEGER NOT NULL,
    uids TEXT NOT NULL
);
INSERT INTO documents_fts(documents_fts,rank) VALUES('secure-delete',1);
