-- Reverse of 20260618000002_add_instance_leases.up.sql (M1, PostgreSQL).

DROP INDEX IF EXISTS idx_leases_session;
DROP INDEX IF EXISTS idx_leases_shard;
DROP INDEX IF EXISTS idx_leases_team;
DROP INDEX IF EXISTS idx_leases_desired_state;
DROP TABLE IF EXISTS instance_leases;

DROP INDEX IF EXISTS idx_shards_org;
DROP INDEX IF EXISTS idx_shards_owner;
DROP TABLE IF EXISTS shards;

DROP TABLE IF EXISTS server_nodes;
