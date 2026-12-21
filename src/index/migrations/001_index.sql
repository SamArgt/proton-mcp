CREATE TABLE account_binding (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    owner TEXT NOT NULL
);
CREATE TABLE index_content (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    version INTEGER NOT NULL CHECK(version>0)
) STRICT;
CREATE TABLE folders (
    name TEXT PRIMARY KEY, generation INTEGER NOT NULL, next_uid INTEGER NOT NULL,
    expected INTEGER NOT NULL, last_synced INTEGER, upper_uid INTEGER NOT NULL,
    indexed_count INTEGER NOT NULL DEFAULT 0, failed_count INTEGER NOT NULL DEFAULT 0,
    truncated_count INTEGER NOT NULL DEFAULT 0, header_only_count INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE documents (
    id INTEGER PRIMARY KEY AUTOINCREMENT, folder TEXT NOT NULL, generation INTEGER NOT NULL,
    uid INTEGER NOT NULL, received_at INTEGER,
    received_key INTEGER GENERATED ALWAYS AS (coalesce(received_at,-9223372036854775808)) VIRTUAL,
    subject TEXT NOT NULL, sender TEXT NOT NULL,
    recipients TEXT NOT NULL, body TEXT NOT NULL, truncated INTEGER NOT NULL,
    failed INTEGER NOT NULL, failed_at INTEGER, has_attachments INTEGER,
    header_only INTEGER NOT NULL DEFAULT 0, retry_stage INTEGER NOT NULL DEFAULT 0,
    retry_bridge TEXT, UNIQUE(folder, generation, uid)
);
CREATE INDEX documents_browse ON documents(folder,generation,received_key DESC,uid DESC);
CREATE VIRTUAL TABLE documents_fts USING fts5(
    subject,sender,recipients,body,content='documents',content_rowid='id',
    tokenize='unicode61 remove_diacritics 2'
);
CREATE TRIGGER documents_ai AFTER INSERT ON documents BEGIN
    INSERT INTO documents_fts(rowid,subject,sender,recipients,body)
    VALUES(new.id,new.subject,new.sender,new.recipients,new.body);
    UPDATE folders SET indexed_count=indexed_count+(new.failed=0),
        failed_count=failed_count+new.failed,
        truncated_count=truncated_count+(new.truncated AND new.failed=0)
    WHERE name=new.folder;
END;
CREATE TRIGGER documents_ad AFTER DELETE ON documents BEGIN
    INSERT INTO documents_fts(documents_fts,rowid,subject,sender,recipients,body)
    VALUES('delete',old.id,old.subject,old.sender,old.recipients,old.body);
    UPDATE folders SET indexed_count=indexed_count-(old.failed=0),
        failed_count=failed_count-old.failed,
        truncated_count=truncated_count-(old.truncated AND old.failed=0)
    WHERE name=old.folder;
END;
CREATE TRIGGER documents_au AFTER UPDATE ON documents BEGIN
    INSERT INTO documents_fts(documents_fts,rowid,subject,sender,recipients,body)
    VALUES('delete',old.id,old.subject,old.sender,old.recipients,old.body);
    INSERT INTO documents_fts(rowid,subject,sender,recipients,body)
    VALUES(new.id,new.subject,new.sender,new.recipients,new.body);
    UPDATE folders SET indexed_count=indexed_count+old.failed-new.failed,
        failed_count=failed_count+new.failed-old.failed,
        truncated_count=truncated_count+(new.truncated AND new.failed=0)-(old.truncated AND old.failed=0)
    WHERE name=new.folder;
END;
CREATE TRIGGER header_only_ai AFTER INSERT ON documents WHEN new.header_only=1 BEGIN
    UPDATE folders SET header_only_count=header_only_count+1 WHERE name=new.folder;
END;
CREATE TRIGGER header_only_ad AFTER DELETE ON documents WHEN old.header_only=1 BEGIN
    UPDATE folders SET header_only_count=header_only_count-1 WHERE name=old.folder;
END;
CREATE TRIGGER header_only_au AFTER UPDATE OF header_only ON documents
WHEN old.header_only<>new.header_only BEGIN
    UPDATE folders SET header_only_count=header_only_count+new.header_only-old.header_only
    WHERE name=new.folder;
END;
CREATE TABLE sessions (
    id INTEGER PRIMARY KEY AUTOINCREMENT, folder TEXT NOT NULL,
    generation INTEGER NOT NULL, filter TEXT NOT NULL, expires INTEGER NOT NULL,
    candidates TEXT NOT NULL
);
INSERT INTO documents_fts(documents_fts,rank) VALUES('secure-delete',1);
