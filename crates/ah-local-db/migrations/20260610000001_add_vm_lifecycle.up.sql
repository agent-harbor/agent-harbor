-- Cloud-VM-Adapters CV14: VM lifecycle persistence + crash recovery.
--
-- Two tables capture every state-mutating interaction the daemon has
-- with a VM adapter (cloud or local) so that on daemon restart we can
-- walk the unfinalized rows, call the adapter's `list` op, and destroy
-- any orphan VMs that were provisioned-but-never-acknowledged
-- (or whose finalization rows are missing for any other reason).
--
-- Design follows
-- `specs/Public/Cloud-VM-Adapters.md` §"Crash-safe lifecycle" and
-- `specs/Public/Cloud-VM-Adapter-Protocol.md` §3.4 ("list" op) +
-- §3.3 ("destroy" op). The schema is intentionally adapter-agnostic
-- so the same row shape is used for cloud adapters (AWS, Hetzner, …)
-- AND for local VmOrchestrator backends (Tart, Lima, UTM) — wrapping
-- the local path through this table fixes the orphan-Tart-VM problem
-- that prepare.sh testing has surfaced repeatedly.
--
-- Lifecycle of `vm_provisioning_attempts`:
--   1. The daemon inserts a row with `state = 'in_flight'`, the
--      adapter request serialized as JSON, the AH session_id, and a
--      fresh attempt_id BEFORE invoking the adapter.
--   2. On success the row is updated to `state = 'success'` with the
--      `vm_id` and `response_json` populated.
--   3. On failure the row is updated to `state = 'failed'` with
--      `error_code` (from the CV13 canonical vocabulary) and message.
--   4. On daemon restart the reconciler walks rows that are still
--      `in_flight`, asks the adapter to `list` VMs tagged with
--      `ah-attempt-id=<attempt_id>`, destroys any matches, and marks
--      the row `reconciled_orphan` (or `reconciled_no_op` if the
--      cloud already cleaned up / never accepted the request).
--
-- `vm_lifecycle_events` is the append-only event log: every adapter
-- op the manager runs against a given attempt is logged here
-- (provision, attach_disk, snapshot_volume, snapshot_vm, restore,
-- destroy, etc.). Each event row carries the op-specific request JSON
-- and either the response or an error. The provisioning-attempts
-- table holds the canonical state for the top-level provisioning
-- attempt; the events table preserves history.

CREATE TABLE IF NOT EXISTS vm_provisioning_attempts (
    attempt_id      TEXT PRIMARY KEY,
    adapter_name    TEXT NOT NULL,
    started_at      TEXT NOT NULL,
    finished_at     TEXT,
    state           TEXT NOT NULL,
    vm_id           TEXT,
    session_id      TEXT,
    request_json    TEXT NOT NULL,
    response_json   TEXT,
    error_code      TEXT,
    error_message   TEXT,
    reconciled_at   TEXT
);

CREATE INDEX IF NOT EXISTS idx_vm_provisioning_attempts_state
    ON vm_provisioning_attempts(state);

CREATE INDEX IF NOT EXISTS idx_vm_provisioning_attempts_session
    ON vm_provisioning_attempts(session_id);

CREATE TABLE IF NOT EXISTS vm_lifecycle_events (
    event_id        TEXT PRIMARY KEY,
    attempt_id      TEXT NOT NULL,
    occurred_at     TEXT NOT NULL,
    op              TEXT NOT NULL,
    request_json    TEXT NOT NULL,
    response_json   TEXT,
    error_code      TEXT,
    error_message   TEXT,
    FOREIGN KEY (attempt_id) REFERENCES vm_provisioning_attempts(attempt_id)
);

CREATE INDEX IF NOT EXISTS idx_vm_lifecycle_events_attempt
    ON vm_lifecycle_events(attempt_id);
