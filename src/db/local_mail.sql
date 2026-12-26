ALTER TABLE mail_accounts ADD COLUMN protocol TEXT NOT NULL DEFAULT 'imap';
ALTER TABLE mail_accounts ADD COLUMN auto_sync BOOLEAN NOT NULL DEFAULT 0;

CREATE INDEX idx_starred ON messages(user_id,folder,received_at) WHERE is_starred=1;
CREATE INDEX idx_unread ON messages(user_id,folder,received_at) WHERE is_read=0;
CREATE INDEX idx_files ON messages(user_id,folder,received_at) WHERE attachment_count>0;

-- The default view scopes the same predicates to a single account.
CREATE INDEX idx_account_starred ON messages(user_id,account_id,folder,received_at) WHERE is_starred=1;
CREATE INDEX idx_account_unread ON messages(user_id,account_id,folder,received_at) WHERE is_read=0;
CREATE INDEX idx_account_files ON messages(user_id,account_id,folder,received_at) WHERE attachment_count>0;

-- The original bodies remain in messages. Flag-only updates never re-index MIME content.
CREATE VIRTUAL TABLE mail_search USING fts5(subject,sender_name,sender_email,preview,body_text,
    content='messages',content_rowid='rowid',tokenize='trigram');
INSERT INTO mail_search(mail_search) VALUES('rebuild');
CREATE TRIGGER search_insert AFTER INSERT ON messages BEGIN
    INSERT INTO mail_search(rowid,subject,sender_name,sender_email,preview,body_text)
    VALUES(new.rowid,new.subject,new.sender_name,new.sender_email,new.preview,new.body_text);
END;
CREATE TRIGGER search_delete AFTER DELETE ON messages BEGIN
    INSERT INTO mail_search(mail_search,rowid,subject,sender_name,sender_email,preview,body_text)
    VALUES('delete',old.rowid,old.subject,old.sender_name,old.sender_email,old.preview,old.body_text);
END;
CREATE TRIGGER search_update AFTER UPDATE OF subject,sender_name,sender_email,preview,body_text ON messages BEGIN
    INSERT INTO mail_search(mail_search,rowid,subject,sender_name,sender_email,preview,body_text)
    VALUES('delete',old.rowid,old.subject,old.sender_name,old.sender_email,old.preview,old.body_text);
    INSERT INTO mail_search(rowid,subject,sender_name,sender_email,preview,body_text)
    VALUES(new.rowid,new.subject,new.sender_name,new.sender_email,new.preview,new.body_text);
END;

-- Absolute desired values, not toggles. NULL means leave that server flag alone.
CREATE TABLE pending_flags (
    message_id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    is_read BOOLEAN, is_starred BOOLEAN, attempted_at INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE remote_ids (
    uid INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL REFERENCES mail_accounts(id) ON DELETE CASCADE,
    remote_id TEXT NOT NULL,
    UNIQUE(account_id, remote_id)
);
CREATE TABLE todos (
    id TEXT PRIMARY KEY, user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    title TEXT NOT NULL, due TEXT, done BOOLEAN NOT NULL DEFAULT 0,
    message_id TEXT REFERENCES messages(id) ON DELETE SET NULL, created_at INTEGER NOT NULL
);
CREATE INDEX todo_owner ON todos(user_id,done,due);
