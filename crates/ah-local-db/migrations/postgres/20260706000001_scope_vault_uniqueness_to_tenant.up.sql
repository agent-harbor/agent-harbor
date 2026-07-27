-- Scope vault device/object uniqueness to the same authority boundary used by
-- the HTTP handlers.

ALTER TABLE vault_devices
    DROP CONSTRAINT IF EXISTS vault_devices_user_id_device_id_key;
CREATE UNIQUE INDEX IF NOT EXISTS idx_vault_devices_user_tenant_device
    ON vault_devices(user_id, tenant_id, device_id)
    WHERE tenant_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_vault_devices_user_personal_device
    ON vault_devices(user_id, device_id)
    WHERE tenant_id IS NULL;

ALTER TABLE vault_objects
    DROP CONSTRAINT IF EXISTS vault_objects_user_id_object_id_key;
CREATE UNIQUE INDEX IF NOT EXISTS idx_vault_objects_user_tenant_object
    ON vault_objects(user_id, tenant_id, object_id)
    WHERE tenant_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_vault_objects_user_personal_object
    ON vault_objects(user_id, object_id)
    WHERE tenant_id IS NULL;
