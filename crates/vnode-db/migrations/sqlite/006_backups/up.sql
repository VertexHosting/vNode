CREATE TABLE IF NOT EXISTS backup_slots (
    id TEXT PRIMARY KEY NOT NULL,
    instance_id TEXT NOT NULL REFERENCES instances(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    storage_engine TEXT NOT NULL,
    max_bytes INTEGER NOT NULL CHECK (max_bytes > 0),
    UNIQUE (instance_id, id)
);

CREATE TABLE IF NOT EXISTS backups (
    id TEXT PRIMARY KEY NOT NULL,
    instance_id TEXT NOT NULL REFERENCES instances(id) ON DELETE RESTRICT,
    name TEXT NOT NULL,
    slot_id TEXT NOT NULL UNIQUE,
    application_id TEXT,
    selection TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    state TEXT NOT NULL CHECK (state IN ('creating','ready','failed','restoring')),
    size_bytes INTEGER NOT NULL DEFAULT 0,
    sha256 TEXT,
    skipped INTEGER NOT NULL DEFAULT 0,
    message TEXT,
    restore_path TEXT,
    FOREIGN KEY (instance_id, slot_id) REFERENCES backup_slots(instance_id, id) ON DELETE RESTRICT
);

CREATE INDEX IF NOT EXISTS backups_by_instance ON backups(instance_id, created_at);
CREATE UNIQUE INDEX IF NOT EXISTS active_backup ON backups(instance_id)
    WHERE state IN ('creating','restoring');
