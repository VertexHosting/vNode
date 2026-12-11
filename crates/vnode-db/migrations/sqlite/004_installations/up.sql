CREATE TABLE installations (
    instance_id TEXT PRIMARY KEY NOT NULL REFERENCES instances(id) ON DELETE CASCADE,
    attempt TEXT NOT NULL,
    blueprint_identifier TEXT NOT NULL,
    blueprint_version TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'succeeded', 'failed', 'interrupted')),
    stage TEXT NOT NULL,
    output TEXT NOT NULL DEFAULT '',
    truncated INTEGER NOT NULL DEFAULT 0,
    message TEXT,
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX installations_state ON installations(state, updated_at);

CREATE TABLE installation_payloads (
    instance_id TEXT PRIMARY KEY NOT NULL REFERENCES installations(instance_id) ON DELETE CASCADE,
    instructions TEXT NOT NULL
);
