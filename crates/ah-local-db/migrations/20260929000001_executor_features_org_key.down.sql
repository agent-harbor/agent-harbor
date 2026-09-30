-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20260929000001_executor_features_org_key: the table is rebuilt with
-- the `(executor_id, feature_name)` key again. Like the PostgreSQL revert,
-- this fails while two organizations both hold a row for the same executor id
-- and feature; it never picks which one to discard. The migration runner
-- applies it in one transaction, so a failed revert changes nothing.

CREATE TABLE executor_features_executor_key (
    executor_id     TEXT NOT NULL,
    feature_name    TEXT NOT NULL,
    feature_version TEXT NOT NULL,
    attributes      BLOB NOT NULL,
    scope           TEXT NOT NULL,
    health          TEXT NOT NULL,
    health_detail   TEXT,
    updated_at      TEXT NOT NULL,
    org_id          TEXT,
    PRIMARY KEY (executor_id, feature_name)
);

INSERT INTO executor_features_executor_key (
    executor_id, feature_name, feature_version, attributes, scope, health,
    health_detail, updated_at, org_id
)
SELECT executor_id, feature_name, feature_version, attributes, scope, health,
       health_detail, updated_at, org_id
  FROM executor_features;

DROP TABLE executor_features;

ALTER TABLE executor_features_executor_key RENAME TO executor_features;

CREATE INDEX executor_features_name
    ON executor_features (feature_name, health);

CREATE INDEX idx_executor_features_org ON executor_features(org_id);
