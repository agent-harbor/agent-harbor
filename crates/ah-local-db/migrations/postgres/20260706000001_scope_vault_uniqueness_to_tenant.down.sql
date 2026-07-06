DROP INDEX IF EXISTS idx_vault_devices_user_tenant_device;
DROP INDEX IF EXISTS idx_vault_devices_user_personal_device;
ALTER TABLE vault_devices
    ADD CONSTRAINT vault_devices_user_id_device_id_key UNIQUE (user_id, device_id);

DROP INDEX IF EXISTS idx_vault_objects_user_tenant_object;
DROP INDEX IF EXISTS idx_vault_objects_user_personal_object;
ALTER TABLE vault_objects
    ADD CONSTRAINT vault_objects_user_id_object_id_key UNIQUE (user_id, object_id);
