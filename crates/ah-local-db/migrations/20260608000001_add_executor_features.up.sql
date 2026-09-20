-- Executor Enrollment M8.d: capability advertisement persistence.
--
-- See specs/Public/Executor-Enrollment.md §6.8 "Feature-set storage".
--
-- Stores the per-executor feature inventory carried by the QUIC control
-- channel's `Hello` message. Each row is one advertised feature on one
-- executor; `(executor_id, feature_name)` is the natural composite key.
--
-- Hello receipt semantics are "full replace": the server deletes all rows
-- for the executor and inserts the fresh set in a single transaction so a
-- partial Hello can never leave a half-stale inventory behind. M8.e will
-- additionally support per-feature health diff updates without a full
-- replace, but the schema is shaped to make both paths cheap.
--
-- Column encodings (must stay in sync with
-- `crates/ah-local-db/src/executor_features.rs`):
--
--   * `attributes` — canonical JSON bytes of the attribute bag (the same
--     encoding the binary-serde path in
--     `ah_domain_types::executor_features::FeatureDescriptor` uses). BLOB
--     keeps the bytes opaque to SQLite collation and lets us round-trip
--     binary-safe content if a future feature ever needs it.
--
--   * `scope` — a serde-tag string ("system_wide", "singleton") for the
--     simple variants; "per_session_account:<u16>" for the parameterized
--     variant. Round-tripped via the encode/decode helpers in the Rust
--     store; SQLite never has to interpret it.
--
--   * `health` — the snake_case enum tag the JSON form uses
--     ("available" | "degraded" | "unavailable"). When the variant carries
--     a reason, that reason lives in `health_detail`; otherwise NULL.
--
--   * `updated_at` — RFC 3339 UTC timestamp written on every replace.
--
-- The covering index on `(feature_name, health)` makes the M8.f scheduler
-- "find executors advertising X and healthy" query a single index scan
-- per requested feature.
CREATE TABLE executor_features (
    executor_id     TEXT NOT NULL,
    feature_name    TEXT NOT NULL,
    feature_version TEXT NOT NULL,
    attributes      BLOB NOT NULL,           -- canonical JSON bytes
    scope           TEXT NOT NULL,
    health          TEXT NOT NULL,
    health_detail   TEXT,
    updated_at      TEXT NOT NULL,
    PRIMARY KEY (executor_id, feature_name)
);

CREATE INDEX executor_features_name
    ON executor_features (feature_name, health);
