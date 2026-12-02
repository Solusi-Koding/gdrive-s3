-- Drive files of replaced/deleted objects wait here for a grace period so in-flight downloads finish.
CREATE TABLE chunk_gc (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL,
    file_id TEXT NOT NULL,
    size INTEGER NOT NULL,
    delete_after INTEGER NOT NULL
);
CREATE INDEX chunk_gc_due ON chunk_gc(delete_after);
