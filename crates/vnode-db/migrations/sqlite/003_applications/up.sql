CREATE TABLE applications (
    id TEXT NOT NULL PRIMARY KEY,
    instance_id TEXT NOT NULL REFERENCES instances(id) ON DELETE CASCADE,
    config TEXT NOT NULL
);
CREATE INDEX applications_instance ON applications(instance_id);
