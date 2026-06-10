-- Rollback M14 issued-SVID table.
DROP INDEX IF EXISTS issued_svids_revoked;
DROP INDEX IF EXISTS issued_svids_vm_id;
DROP TABLE IF EXISTS issued_svids;
