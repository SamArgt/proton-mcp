-- v5. Keep existing UIDs, FTS row IDs and folder checkpoints intact.
ALTER TABLE documents ADD COLUMN header_only INTEGER NOT NULL DEFAULT 0;
ALTER TABLE documents ADD COLUMN retry_stage INTEGER NOT NULL DEFAULT 0;
ALTER TABLE documents ADD COLUMN retry_bridge TEXT;
ALTER TABLE folders ADD COLUMN header_only_count INTEGER NOT NULL DEFAULT 0;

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
