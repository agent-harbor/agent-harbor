-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Executor capability inventory (Executor-Enrollment.md §6.8 "Feature-set
-- storage") on the hosted backend. The SQLite genesis has always created this
-- table; the PostgreSQL genesis never did, so every hosted placement that
-- declared a requirement failed with "placement store error".
--
-- `org_id` is the organization authorized by the executor's own issued SVID:
-- the executor gateway stamps it from the `issued_svids` row it validated at
-- the mTLS handshake, never from the cleartext `Hello`. The rows are tenant
-- data (Executor-Enrollment.md §6.8: "tenant admins see executors in their
-- tenant"), so `ah-migrate` converges the relation to forced tenant row-level
-- security keyed on this column; hosted placement reads it only inside the
-- requesting organization's signed transaction. See
-- `crates/ah-migrate/src/lib.rs` for the policies and grants.
--
-- The column is NOT NULL here: a hosted row without an organization would be
-- invisible to every signed reader, so a writer that cannot name one must fail
-- loudly instead. Deleting an organization deletes its executors' inventory.

CREATE TABLE executor_features (
    executor_id text NOT NULL,
    feature_name text NOT NULL,
    feature_version text NOT NULL,
    attributes bytea NOT NULL,
    scope text NOT NULL,
    health text NOT NULL,
    health_detail text,
    updated_at text NOT NULL,
    org_id uuid NOT NULL
);

ALTER TABLE ONLY executor_features
    ADD CONSTRAINT executor_features_pkey PRIMARY KEY (executor_id, feature_name);

ALTER TABLE ONLY executor_features
    ADD CONSTRAINT executor_features_org_id_fkey FOREIGN KEY (org_id) REFERENCES orgs(id) ON DELETE CASCADE;

CREATE INDEX executor_features_name ON executor_features USING btree (feature_name, health);

CREATE INDEX idx_executor_features_org ON executor_features USING btree (org_id);
