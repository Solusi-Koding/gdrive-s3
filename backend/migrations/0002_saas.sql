CREATE TABLE users (
    id TEXT PRIMARY KEY,
    email TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL DEFAULT '',
    password_hash TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'user',
    disabled INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);

INSERT OR IGNORE INTO users (id, email, name, password_hash, role, disabled, created_at)
VALUES ('admin', 'admin@gdrive-s3.local', 'Platform Admin', '', 'admin', 0, strftime('%s', 'now'));

ALTER TABLE accounts ADD COLUMN user_id TEXT NOT NULL DEFAULT 'admin';
CREATE INDEX accounts_user ON accounts(user_id);

ALTER TABLE buckets ADD COLUMN user_id TEXT NOT NULL DEFAULT 'admin';
CREATE INDEX buckets_user ON buckets(user_id);

ALTER TABLE access_keys ADD COLUMN user_id TEXT NOT NULL DEFAULT 'admin';
CREATE INDEX access_keys_user ON access_keys(user_id);

ALTER TABLE multipart_uploads ADD COLUMN user_id TEXT NOT NULL DEFAULT 'admin';
CREATE INDEX multipart_uploads_user ON multipart_uploads(user_id);
