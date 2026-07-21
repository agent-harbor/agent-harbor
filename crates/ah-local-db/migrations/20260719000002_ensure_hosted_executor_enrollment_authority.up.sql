-- M7-BYO1 portability repair: the original M13/M14 enrollment migrations
-- predated the repository's split SQLite/PostgreSQL migration trees. Existing
-- SQLite databases already have these tables; CREATE IF NOT EXISTS makes this
-- current-version migration a no-op there while ensuring upgraded hosted
-- PostgreSQL databases apply the authority schema after their latest recorded
-- migration version.
CREATE TABLE IF NOT EXISTS enrollment_jtis (
    jti          TEXT PRIMARY KEY,
    exp          INTEGER NOT NULL,
    consumed_at  INTEGER NOT NULL,
    vm_id        TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS enrollment_jtis_exp ON enrollment_jtis (exp);

CREATE TABLE IF NOT EXISTS bootstrap_pickups (
    vm_id              TEXT PRIMARY KEY,
    pickup_token       TEXT NOT NULL,
    pickup_token_jti   TEXT NOT NULL UNIQUE,
    pickup_token_exp   INTEGER NOT NULL,
    full_payload       BLOB NOT NULL,
    consumed_at        INTEGER,
    created_at         INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS bootstrap_pickups_exp ON bootstrap_pickups (pickup_token_exp);

CREATE TABLE IF NOT EXISTS issued_svids (
    serial_hex   TEXT PRIMARY KEY,
    tenant       TEXT NOT NULL,
    project      TEXT,
    vm_id        TEXT NOT NULL,
    spiffe_id    TEXT NOT NULL,
    issued_at    INTEGER NOT NULL,
    expires_at   INTEGER NOT NULL,
    revoked_at   INTEGER
);

CREATE INDEX IF NOT EXISTS issued_svids_vm_id ON issued_svids (vm_id);
CREATE INDEX IF NOT EXISTS issued_svids_revoked ON issued_svids (revoked_at);
