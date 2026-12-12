CREATE TABLE network_entries (
    id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('bridge', 'ip_pool', 'port_pool', 'interface', 'port', 'plan')),
    instance_id TEXT REFERENCES instances(id) ON DELETE CASCADE,
    state TEXT NOT NULL CHECK (state IN ('pending', 'applied', 'releasing', 'drifted', 'failed')),
    data TEXT NOT NULL
);

CREATE INDEX network_entries_instance ON network_entries(instance_id);
CREATE INDEX network_entries_kind ON network_entries(kind);

CREATE TABLE network_claims (
    resource TEXT PRIMARY KEY NOT NULL,
    entry_id TEXT NOT NULL REFERENCES network_entries(id) ON DELETE CASCADE
);

CREATE INDEX network_claims_entry ON network_claims(entry_id);
