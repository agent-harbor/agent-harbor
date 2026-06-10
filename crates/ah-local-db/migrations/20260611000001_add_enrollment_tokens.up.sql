-- Executor Enrollment M13: bootstrap-token replay store + bootstrap-pickup staging.
--
-- See specs/Public/Executor-Enrollment.md §3.7 and
-- specs/Public/Cloud-VM-Bootstrap-Wire.md §§2,5.
--
-- The `enrollment_jtis` table enforces single-use semantics for the per-VM
-- bootstrap-token JWTs minted by the access-point server. Insertion is the
-- "consume" step: the PRIMARY KEY constraint causes a duplicate jti to fail
-- with a UNIQUE violation, which the handler maps to `409 token_already_used`.
--
-- A best-effort cleanup query is invoked lazily by the handler (~1% of
-- successful inserts) to keep the table bounded — see the
-- `prune_expired_enrollment_jtis` helper in
-- `crates/ah-local-db/src/enrollment.rs`. Default retention beyond `exp`
-- is 24 h so a slow restart can still reject replays in flight from the
-- daemon side.
CREATE TABLE enrollment_jtis (
    jti          TEXT PRIMARY KEY,
    exp          INTEGER NOT NULL,           -- unix timestamp (seconds)
    consumed_at  INTEGER NOT NULL,           -- unix timestamp (seconds)
    vm_id        TEXT NOT NULL
);

CREATE INDEX enrollment_jtis_exp ON enrollment_jtis (exp);

-- The `bootstrap_pickups` table backs the second-stage fetch path
-- described in Cloud-VM-Bootstrap-Wire.md §5. Stage-1 user-data carries
-- a short-lived pickup token; the server-side row holds the full
-- BootstrapPayload until the in-guest enroller redeems the token at
-- POST /api/v1/executors/bootstrap-pickup/{vm_id}. Single-use is
-- enforced by `consumed_at`: once set, subsequent reads return
-- `409 token_already_used`.
--
-- The pickup_token_jti is independent of the main enrollment JWT jti
-- (a pickup token is a *carrier* for the full payload, not the
-- bootstrap-enrollment proof itself), so we track it separately. The
-- UNIQUE constraint ensures pickup tokens are also not reissued under
-- a different vm_id.
CREATE TABLE bootstrap_pickups (
    vm_id              TEXT PRIMARY KEY,
    pickup_token       TEXT NOT NULL,
    pickup_token_jti   TEXT NOT NULL UNIQUE,
    pickup_token_exp   INTEGER NOT NULL,    -- unix timestamp (seconds)
    full_payload       BLOB NOT NULL,        -- BootstrapPayload JSON bytes
    consumed_at        INTEGER,              -- NULL until first redemption
    created_at         INTEGER NOT NULL
);

CREATE INDEX bootstrap_pickups_exp ON bootstrap_pickups (pickup_token_exp);
