-- Down-migration for Durable-Execution-State-and-HA M4 operations outbox.
DROP TABLE IF EXISTS executor_accepted_epochs;
DROP TABLE IF EXISTS operations;
