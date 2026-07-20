-- M7-BYO1 portability repair. M13/M14 originally added this enrollment
-- authority only to the SQLite migration tree. Keep this at the current
-- migration version (rather than backfilling an older version number) so an
-- already-migrated hosted PostgreSQL database is guaranteed to execute it.
CREATE TABLE IF NOT EXISTS enrollment_jtis (
    jti          TEXT PRIMARY KEY,
    exp          BIGINT NOT NULL,
    consumed_at  BIGINT NOT NULL,
    vm_id        TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS enrollment_jtis_exp ON enrollment_jtis (exp);

CREATE TABLE IF NOT EXISTS bootstrap_pickups (
    vm_id              TEXT PRIMARY KEY,
    pickup_token       TEXT NOT NULL,
    pickup_token_jti   TEXT NOT NULL UNIQUE,
    pickup_token_exp   BIGINT NOT NULL,
    full_payload       BYTEA NOT NULL,
    consumed_at        BIGINT,
    created_at         BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS bootstrap_pickups_exp ON bootstrap_pickups (pickup_token_exp);

CREATE TABLE IF NOT EXISTS issued_svids (
    serial_hex   TEXT PRIMARY KEY,
    tenant       TEXT NOT NULL,
    project      TEXT,
    vm_id        TEXT NOT NULL,
    spiffe_id    TEXT NOT NULL,
    issued_at    BIGINT NOT NULL,
    expires_at   BIGINT NOT NULL,
    revoked_at   BIGINT
);

CREATE INDEX IF NOT EXISTS issued_svids_vm_id ON issued_svids (vm_id);
CREATE INDEX IF NOT EXISTS issued_svids_revoked ON issued_svids (revoked_at);
