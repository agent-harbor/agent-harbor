-- PostgreSQL feature parity for hosted channel management and scheduled tasks.
--
-- The original SQLite migrations predated the PostgreSQL migration twin and
-- were never copied into it.  Hosted serving consequently started background
-- workers against tables that did not exist.  Keep the TEXT/INTEGER encodings
-- used by the shared sqlx::Any stores so one set of bind/decode logic works on
-- both backends. During the rolling rename window exact old binaries address
-- `tenant_id` while current binaries address `org_id`, so every tenant-scoped
-- parity table carries synchronized dual keys. `team_id` is the nullable OT1
-- sub-scope on scheduled work.

CREATE OR REPLACE FUNCTION ah_hosted_parity_dual_key_fn() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $parity$
DECLARE tenant_changed boolean; org_changed boolean;
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NEW.tenant_id IS NULL AND NEW.org_id IS NULL THEN
            RAISE EXCEPTION USING ERRCODE = '23514',
                MESSAGE = 'tenant_id or org_id is required';
        ELSIF NEW.tenant_id IS NOT NULL AND NEW.org_id IS NOT NULL
              AND NEW.tenant_id IS DISTINCT FROM NEW.org_id THEN
            RAISE EXCEPTION USING ERRCODE = '23514',
                MESSAGE = 'tenant_id and org_id must identify the same organization';
        END IF;
        NEW.tenant_id := COALESCE(NEW.tenant_id, NEW.org_id);
        NEW.org_id := COALESCE(NEW.org_id, NEW.tenant_id);
        RETURN NEW;
    END IF;
    tenant_changed := NEW.tenant_id IS DISTINCT FROM OLD.tenant_id;
    org_changed := NEW.org_id IS DISTINCT FROM OLD.org_id;
    IF tenant_changed AND org_changed THEN
        IF NEW.tenant_id IS DISTINCT FROM NEW.org_id THEN
            RAISE EXCEPTION USING ERRCODE = '23514',
                MESSAGE = 'tenant_id and org_id updates diverged';
        END IF;
    ELSIF tenant_changed THEN
        NEW.org_id := NEW.tenant_id;
    ELSIF org_changed THEN
        NEW.tenant_id := NEW.org_id;
    ELSIF NEW.tenant_id IS DISTINCT FROM NEW.org_id THEN
        RAISE EXCEPTION USING ERRCODE = '23514',
            MESSAGE = 'tenant_id and org_id must identify the same organization';
    END IF;
    RETURN NEW;
END
$parity$;
REVOKE ALL ON FUNCTION ah_hosted_parity_dual_key_fn() FROM PUBLIC;

CREATE TABLE IF NOT EXISTS channels (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    org_id TEXT NOT NULL,
    channel_type TEXT NOT NULL,
    chat_id TEXT,
    purpose TEXT,
    status TEXT NOT NULL DEFAULT 'active'
        CHECK (status IN ('active', 'paused', 'errored')),
    agent TEXT,
    workspace_path TEXT,
    model TEXT,
    config_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    last_error TEXT,
    last_error_at TEXT,
    transport TEXT NOT NULL DEFAULT 'long_poll',
    webhook_secret TEXT,
    webhook_url TEXT,
    production INTEGER NOT NULL DEFAULT 0,
    CONSTRAINT ah_hosted_parity_channels_keys_equal
        CHECK (tenant_id IS NOT DISTINCT FROM org_id)
);
CREATE INDEX IF NOT EXISTS idx_channels_tenant ON channels(tenant_id);
CREATE INDEX IF NOT EXISTS idx_channels_org ON channels(org_id);
CREATE INDEX IF NOT EXISTS idx_channels_status ON channels(status);
CREATE INDEX IF NOT EXISTS idx_channels_org_type ON channels(org_id, channel_type);
CREATE INDEX IF NOT EXISTS idx_channels_webhook_secret ON channels(webhook_secret);
CREATE OR REPLACE TRIGGER ah_hosted_parity_dual_channels
    BEFORE INSERT OR UPDATE OF tenant_id, org_id ON channels
    FOR EACH ROW EXECUTE FUNCTION ah_hosted_parity_dual_key_fn();

CREATE TABLE IF NOT EXISTS channel_secrets (
    channel_id TEXT PRIMARY KEY REFERENCES channels(id) ON DELETE CASCADE,
    tenant_id TEXT NOT NULL,
    org_id TEXT NOT NULL,
    nonce BYTEA NOT NULL,
    ciphertext BYTEA NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CONSTRAINT ah_hosted_parity_channel_secrets_keys_equal
        CHECK (tenant_id IS NOT DISTINCT FROM org_id)
);
CREATE INDEX IF NOT EXISTS idx_channel_secrets_tenant ON channel_secrets(tenant_id);
CREATE INDEX IF NOT EXISTS idx_channel_secrets_org ON channel_secrets(org_id);
CREATE OR REPLACE TRIGGER ah_hosted_parity_dual_channel_secrets
    BEFORE INSERT OR UPDATE OF tenant_id, org_id ON channel_secrets
    FOR EACH ROW EXECUTE FUNCTION ah_hosted_parity_dual_key_fn();

CREATE TABLE IF NOT EXISTS tenant_data_keys (
    tenant_id TEXT PRIMARY KEY,
    org_id TEXT NOT NULL UNIQUE,
    wrapped_dek_nonce BYTEA NOT NULL,
    wrapped_dek_ciphertext BYTEA NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CONSTRAINT ah_hosted_parity_tenant_data_keys_keys_equal
        CHECK (tenant_id IS NOT DISTINCT FROM org_id)
);
CREATE OR REPLACE TRIGGER ah_hosted_parity_dual_tenant_data_keys
    BEFORE INSERT OR UPDATE OF tenant_id, org_id ON tenant_data_keys
    FOR EACH ROW EXECUTE FUNCTION ah_hosted_parity_dual_key_fn();

CREATE TABLE IF NOT EXISTS channel_messages (
    id BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    org_id TEXT NOT NULL,
    channel_type TEXT NOT NULL,
    conversation_id TEXT NOT NULL,
    external_message_id TEXT,
    timestamp BIGINT NOT NULL,
    direction TEXT NOT NULL CHECK (direction IN ('inbound', 'outbound')),
    sender TEXT NOT NULL,
    content TEXT NOT NULL,
    session_id TEXT,
    created_at TEXT NOT NULL,
    CONSTRAINT ah_hosted_parity_channel_messages_keys_equal
        CHECK (tenant_id IS NOT DISTINCT FROM org_id)
);
CREATE INDEX IF NOT EXISTS idx_channel_messages_conv
    ON channel_messages(channel_type, conversation_id, timestamp);
CREATE INDEX IF NOT EXISTS idx_channel_messages_tenant ON channel_messages(tenant_id);
CREATE INDEX IF NOT EXISTS idx_channel_messages_org ON channel_messages(org_id);
CREATE INDEX IF NOT EXISTS idx_channel_messages_session ON channel_messages(session_id);
CREATE OR REPLACE TRIGGER ah_hosted_parity_dual_channel_messages
    BEFORE INSERT OR UPDATE OF tenant_id, org_id ON channel_messages
    FOR EACH ROW EXECUTE FUNCTION ah_hosted_parity_dual_key_fn();

CREATE TABLE IF NOT EXISTS chat_user_bindings (
    id BIGSERIAL PRIMARY KEY,
    channel_type TEXT NOT NULL DEFAULT 'telegram',
    platform_user_id TEXT NOT NULL,
    platform_chat_id TEXT NOT NULL,
    tenant_id TEXT NOT NULL,
    org_id TEXT NOT NULL,
    ah_user_id TEXT NOT NULL,
    bound_at TEXT NOT NULL,
    revoked_at TEXT,
    last_seen_at TEXT,
    delivery_failed_at TEXT,
    CONSTRAINT ah_hosted_parity_chat_user_bindings_keys_equal
        CHECK (tenant_id IS NOT DISTINCT FROM org_id)
);
CREATE INDEX IF NOT EXISTS idx_chat_user_bindings_tenant ON chat_user_bindings(tenant_id);
CREATE INDEX IF NOT EXISTS idx_chat_user_bindings_org ON chat_user_bindings(org_id);
CREATE INDEX IF NOT EXISTS idx_chat_user_bindings_ah_user ON chat_user_bindings(ah_user_id);
CREATE INDEX IF NOT EXISTS idx_chat_user_bindings_platform_user
    ON chat_user_bindings(channel_type, platform_user_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_chat_user_bindings_unique_active
    ON chat_user_bindings(channel_type, platform_user_id, tenant_id)
    WHERE revoked_at IS NULL;
CREATE OR REPLACE TRIGGER ah_hosted_parity_dual_chat_user_bindings
    BEFORE INSERT OR UPDATE OF tenant_id, org_id ON chat_user_bindings
    FOR EACH ROW EXECUTE FUNCTION ah_hosted_parity_dual_key_fn();

CREATE TABLE IF NOT EXISTS chat_room_bindings (
    id BIGSERIAL PRIMARY KEY,
    channel_type TEXT NOT NULL,
    platform_chat_id TEXT NOT NULL,
    tenant_id TEXT NOT NULL,
    org_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    bound_by_ah_user_id TEXT NOT NULL,
    bound_at TEXT NOT NULL,
    revoked_at TEXT,
    CONSTRAINT ah_hosted_parity_chat_room_bindings_keys_equal
        CHECK (tenant_id IS NOT DISTINCT FROM org_id)
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_chat_room_bindings_active_unique
    ON chat_room_bindings(channel_type, platform_chat_id) WHERE revoked_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_chat_room_bindings_workspace ON chat_room_bindings(workspace_id);
CREATE INDEX IF NOT EXISTS idx_chat_room_bindings_tenant ON chat_room_bindings(tenant_id);
CREATE INDEX IF NOT EXISTS idx_chat_room_bindings_org ON chat_room_bindings(org_id);
CREATE OR REPLACE TRIGGER ah_hosted_parity_dual_chat_room_bindings
    BEFORE INSERT OR UPDATE OF tenant_id, org_id ON chat_room_bindings
    FOR EACH ROW EXECUTE FUNCTION ah_hosted_parity_dual_key_fn();

CREATE TABLE IF NOT EXISTS chat_rbac_mappings (
    id BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    org_id TEXT NOT NULL,
    workspace_id TEXT,
    channel_type TEXT NOT NULL,
    platform_role TEXT NOT NULL,
    ah_workspace_role TEXT NOT NULL,
    created_at TEXT NOT NULL,
    CONSTRAINT ah_hosted_parity_chat_rbac_mappings_keys_equal
        CHECK (tenant_id IS NOT DISTINCT FROM org_id)
);
CREATE INDEX IF NOT EXISTS idx_chat_rbac_mappings_workspace
    ON chat_rbac_mappings(tenant_id, workspace_id, channel_type);
CREATE INDEX IF NOT EXISTS idx_chat_rbac_mappings_org
    ON chat_rbac_mappings(org_id, workspace_id, channel_type);
CREATE OR REPLACE TRIGGER ah_hosted_parity_dual_chat_rbac_mappings
    BEFORE INSERT OR UPDATE OF tenant_id, org_id ON chat_rbac_mappings
    FOR EACH ROW EXECUTE FUNCTION ah_hosted_parity_dual_key_fn();

-- JTI consumption is intentionally global: the current store API records the
-- one-time identifier before it resolves tenant context. Preserve both optional
-- historical/current metadata names for rolling readers, but require them to
-- be either jointly absent (the normal path) or equal. This relation is not a
-- forced-RLS root and remains available only to the restricted app roles.
CREATE TABLE IF NOT EXISTS start_token_uses (
    jti TEXT PRIMARY KEY,
    consumed_at TEXT NOT NULL,
    tenant_id TEXT,
    org_id TEXT,
    ah_user_id TEXT,
    platform_user_id TEXT,
    CONSTRAINT ah_hosted_parity_start_token_uses_keys_equal
        CHECK (tenant_id IS NOT DISTINCT FROM org_id)
);

-- Not a direct RLS root: handlers authorize through the owning session before
-- reading this UUID-keyed recording index.
CREATE TABLE IF NOT EXISTS recordings_index (
    session_id TEXT PRIMARY KEY,
    events_ahr_path TEXT NOT NULL,
    acknowledged_seq BIGINT NOT NULL DEFAULT 0,
    finalized INTEGER NOT NULL DEFAULT 0,
    final_event_seq BIGINT,
    finalized_at TEXT
);

CREATE TABLE IF NOT EXISTS scheduled_tasks (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    org_id TEXT NOT NULL,
    team_id TEXT,
    name TEXT NOT NULL,
    description TEXT,
    status TEXT NOT NULL,
    paused_until TEXT,
    schedule_spec_json TEXT NOT NULL,
    target_spec_json TEXT NOT NULL,
    concurrency_policy TEXT NOT NULL,
    misfire_policy_json TEXT NOT NULL,
    history_retention_json TEXT NOT NULL,
    next_fire_at TEXT,
    last_fire_at TEXT,
    last_run_state TEXT,
    consecutive_failure_count INTEGER NOT NULL DEFAULT 0,
    timeout_secs INTEGER,
    notify_on_failure INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (tenant_id, name),
    UNIQUE (org_id, name),
    CONSTRAINT ah_hosted_parity_scheduled_tasks_keys_equal
        CHECK (tenant_id IS NOT DISTINCT FROM org_id)
);
CREATE INDEX IF NOT EXISTS ix_scheduled_tasks_due
    ON scheduled_tasks(status, next_fire_at) WHERE status = 'Enabled';
CREATE INDEX IF NOT EXISTS ix_scheduled_tasks_org ON scheduled_tasks(org_id);
CREATE INDEX IF NOT EXISTS ix_scheduled_tasks_tenant ON scheduled_tasks(tenant_id);
CREATE INDEX IF NOT EXISTS idx_scheduled_tasks_team ON scheduled_tasks(org_id, team_id);
CREATE OR REPLACE TRIGGER ah_hosted_parity_dual_scheduled_tasks
    BEFORE INSERT OR UPDATE OF tenant_id, org_id ON scheduled_tasks
    FOR EACH ROW EXECUTE FUNCTION ah_hosted_parity_dual_key_fn();

CREATE TABLE IF NOT EXISTS scheduled_task_runs (
    id TEXT PRIMARY KEY,
    scheduled_task_id TEXT NOT NULL REFERENCES scheduled_tasks(id) ON DELETE CASCADE,
    tenant_id TEXT NOT NULL,
    org_id TEXT NOT NULL,
    team_id TEXT,
    fire_at TEXT NOT NULL,
    started_at TEXT,
    ended_at TEXT,
    state TEXT NOT NULL,
    target_session_id TEXT,
    target_task_id TEXT,
    error TEXT,
    skipped_reason TEXT,
    failure_reason TEXT,
    metadata_json TEXT,
    created_at TEXT NOT NULL,
    UNIQUE (scheduled_task_id, fire_at),
    CONSTRAINT ah_hosted_parity_scheduled_task_runs_keys_equal
        CHECK (tenant_id IS NOT DISTINCT FROM org_id)
);
CREATE INDEX IF NOT EXISTS ix_scheduled_task_runs_task
    ON scheduled_task_runs(scheduled_task_id, fire_at DESC);
CREATE INDEX IF NOT EXISTS ix_scheduled_task_runs_state
    ON scheduled_task_runs(state)
    WHERE state IN ('Pending', 'Provisioning', 'Running');
CREATE OR REPLACE TRIGGER ah_hosted_parity_dual_scheduled_task_runs
    BEFORE INSERT OR UPDATE OF tenant_id, org_id ON scheduled_task_runs
    FOR EACH ROW EXECUTE FUNCTION ah_hosted_parity_dual_key_fn();

CREATE TABLE IF NOT EXISTS scheduled_task_run_extras (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL UNIQUE REFERENCES scheduled_task_runs(id) ON DELETE CASCADE,
    tenant_id TEXT NOT NULL,
    org_id TEXT NOT NULL,
    team_id TEXT,
    override_prompt TEXT,
    labels_json TEXT,
    created_at TEXT NOT NULL,
    CONSTRAINT ah_hosted_parity_scheduled_task_run_extras_keys_equal
        CHECK (tenant_id IS NOT DISTINCT FROM org_id)
);
CREATE INDEX IF NOT EXISTS ix_run_extras_tenant ON scheduled_task_run_extras(tenant_id);
CREATE INDEX IF NOT EXISTS ix_run_extras_org ON scheduled_task_run_extras(org_id);
CREATE OR REPLACE TRIGGER ah_hosted_parity_dual_scheduled_task_run_extras
    BEFORE INSERT OR UPDATE OF tenant_id, org_id ON scheduled_task_run_extras
    FOR EACH ROW EXECUTE FUNCTION ah_hosted_parity_dual_key_fn();

CREATE TABLE IF NOT EXISTS scheduled_tasks_wakeup_signals (
    id BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    org_id TEXT NOT NULL,
    team_id TEXT,
    scheduled_task_id TEXT,
    kind TEXT NOT NULL,
    created_at TEXT NOT NULL,
    consumed_at TEXT,
    CONSTRAINT ah_hosted_parity_scheduled_tasks_wakeup_signals_keys_equal
        CHECK (tenant_id IS NOT DISTINCT FROM org_id)
);
CREATE INDEX IF NOT EXISTS ix_st_wakeup_unconsumed_tenant
    ON scheduled_tasks_wakeup_signals(tenant_id, created_at)
    WHERE consumed_at IS NULL;
CREATE INDEX IF NOT EXISTS ix_st_wakeup_unconsumed
    ON scheduled_tasks_wakeup_signals(org_id, created_at)
    WHERE consumed_at IS NULL;
CREATE OR REPLACE TRIGGER ah_hosted_parity_dual_scheduled_tasks_wakeup_signals
    BEFORE INSERT OR UPDATE OF tenant_id, org_id ON scheduled_tasks_wakeup_signals
    FOR EACH ROW EXECUTE FUNCTION ah_hosted_parity_dual_key_fn();
