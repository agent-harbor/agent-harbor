-- Durable-Execution-State-and-HA M3: drop the unknown-resource quarantine.
DROP INDEX IF EXISTS idx_quarantine_owner;
DROP TABLE IF EXISTS unknown_resource_quarantine;
