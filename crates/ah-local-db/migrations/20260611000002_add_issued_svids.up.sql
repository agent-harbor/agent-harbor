-- Executor Enrollment M14: persist the issued-SVID table previously held in
-- a process-local HashMap by `EnrollmentService::issued_svid_serials`.
--
-- See specs/Public/Executor-Enrollment.md §6.7.1 and the M14 plan-file
-- "Persist issued-SVID table to SQLite" deliverable. The mTLS-with-existing
-- SVID rotation path (`rotate_svid_by_serial`) consults this table; the
-- presence state machine sets `revoked_at` to a non-NULL timestamp when the
-- reaper revokes a stale executor's identity.
--
-- The `serial_hex` column matches `IssuedSvid.serial_hex` (lowercase hex,
-- no `:` separator) so the rotation handler can look up by the value carried
-- in the presented client cert without re-encoding.
CREATE TABLE issued_svids (
    serial_hex   TEXT PRIMARY KEY,
    tenant       TEXT NOT NULL,
    project      TEXT,
    vm_id        TEXT NOT NULL,
    spiffe_id    TEXT NOT NULL,
    issued_at    INTEGER NOT NULL,           -- unix timestamp (seconds)
    expires_at   INTEGER NOT NULL,           -- unix timestamp (seconds)
    revoked_at   INTEGER                     -- NULL until the row is revoked
);

CREATE INDEX issued_svids_vm_id ON issued_svids (vm_id);
CREATE INDEX issued_svids_revoked ON issued_svids (revoked_at);
