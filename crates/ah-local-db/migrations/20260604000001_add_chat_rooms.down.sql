-- Drop M7 Slice 1 group-rooms, org-installs, and RBAC mappings tables
-- + their indexes in reverse order.
DROP INDEX IF EXISTS idx_chat_rbac_mappings_workspace;
DROP TABLE IF EXISTS chat_rbac_mappings;

DROP INDEX IF EXISTS idx_chat_org_installs_tenant;
DROP INDEX IF EXISTS idx_chat_org_installs_active_unique;
DROP TABLE IF EXISTS chat_org_installs;

DROP INDEX IF EXISTS idx_chat_room_bindings_tenant;
DROP INDEX IF EXISTS idx_chat_room_bindings_workspace;
DROP INDEX IF EXISTS idx_chat_room_bindings_active_unique;
DROP TABLE IF EXISTS chat_room_bindings;
