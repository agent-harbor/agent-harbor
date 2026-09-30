-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The executor capability inventory is keyed by organization too. This
-- mirrors the PostgreSQL migration of the same version, which explains why:
-- an executor id is not unique across organizations, so each organization's
-- inventory of one executor id has to be able to exist on its own.
--
-- SQLite cannot change a primary key in place, so the table is rebuilt with
-- the same columns, rows and indexes, in the migration runner's transaction. `org_id` is nullable here (a row
-- written without an organization is the local single-fleet inventory), and a
-- primary key column of an ordinary SQLite table admits NULL and treats every
-- NULL as distinct. The partial unique index therefore keeps unstamped rows
-- unique per `(executor_id, feature_name)`, as the old key did.

CREATE TABLE executor_features_org_key (
    executor_id     TEXT NOT NULL,
    feature_name    TEXT NOT NULL,
    feature_version TEXT NOT NULL,
    attributes      BLOB NOT NULL,           -- canonical JSON bytes
    scope           TEXT NOT NULL,
    health          TEXT NOT NULL,
    health_detail   TEXT,
    updated_at      TEXT NOT NULL,
    org_id          TEXT,
    PRIMARY KEY (executor_id, feature_name, org_id)
);

INSERT INTO executor_features_org_key (
    executor_id, feature_name, feature_version, attributes, scope, health,
    health_detail, updated_at, org_id
)
SELECT executor_id, feature_name, feature_version, attributes, scope, health,
       health_detail, updated_at, org_id
  FROM executor_features;

DROP TABLE executor_features;

ALTER TABLE executor_features_org_key RENAME TO executor_features;

CREATE INDEX executor_features_name
    ON executor_features (feature_name, health);

CREATE INDEX idx_executor_features_org ON executor_features(org_id);

CREATE UNIQUE INDEX executor_features_unstamped_key
    ON executor_features (executor_id, feature_name)
    WHERE org_id IS NULL;
