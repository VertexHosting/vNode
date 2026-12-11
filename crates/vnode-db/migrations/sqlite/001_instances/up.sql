CREATE TABLE IF NOT EXISTS instances (
    id TEXT PRIMARY KEY,
    incus_name TEXT NOT NULL UNIQUE
        CHECK (length(incus_name) BETWEEN 1 AND 63),
    name TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    provisioning_status TEXT NOT NULL DEFAULT 'creating'
        CHECK (provisioning_status IN ('creating', 'ready', 'failed')),
    incus_operation_id TEXT
);
