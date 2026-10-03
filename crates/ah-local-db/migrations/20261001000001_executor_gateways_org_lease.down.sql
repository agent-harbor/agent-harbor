-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261001000001_executor_gateways_org_lease: the ownership lease is
-- keyed by executor id alone again. The rows are copied without their
-- organization; the copy fails, and the runner's transaction changes nothing,
-- while two organizations hold a lease on one executor id.

CREATE TABLE executor_gateways_by_executor (
    cell_id        TEXT NOT NULL,
    executor_id    TEXT PRIMARY KEY,
    owner_node     TEXT,
    epoch          INTEGER NOT NULL DEFAULT 0,
    lease_deadline TEXT,
    svid_serial    TEXT,
    FOREIGN KEY (owner_node) REFERENCES server_nodes(node_id)
);

INSERT INTO executor_gateways_by_executor (
    cell_id, executor_id, owner_node, epoch, lease_deadline, svid_serial
)
SELECT cell_id, executor_id, owner_node, epoch, lease_deadline, svid_serial
  FROM executor_gateways;

DROP TABLE executor_gateways;

ALTER TABLE executor_gateways_by_executor RENAME TO executor_gateways;

CREATE INDEX idx_executor_gateways_owner ON executor_gateways(owner_node);
