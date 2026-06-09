-- Cloud-VM-Adapters CV14: drop VM lifecycle tables.
DROP INDEX IF EXISTS idx_vm_lifecycle_events_attempt;
DROP TABLE IF EXISTS vm_lifecycle_events;
DROP INDEX IF EXISTS idx_vm_provisioning_attempts_session;
DROP INDEX IF EXISTS idx_vm_provisioning_attempts_state;
DROP TABLE IF EXISTS vm_provisioning_attempts;
