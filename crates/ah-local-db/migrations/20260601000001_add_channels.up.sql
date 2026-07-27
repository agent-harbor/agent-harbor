-- M1 (Telegram-Chat initiative): multi-tenant DB-backed channel registry.
--
-- Replaces the `.ah/channels.toml` filesystem registry used by the M0 chat
-- dispatcher.  Tokens are now persisted in the database under envelope
-- encryption (per-tenant DEK wrapped by the server master KEK), so the
-- server can serve many tenants without dropping plaintext credentials
-- on disk.
--
-- Three tables land together:
--
--   channels         — one row per registered communication channel.
--                      `chat_id` is nullable from the start: M2's deep-link
--                      onboarding flow binds end users to channels at
--                      runtime instead of via static config, so the column
--                      stays NULL until the binding lands.  `purpose` is
--                      similarly forward-looking — M2 marks the shared
--                      platform bot with `purpose = 'platform'`.
--
--   channel_secrets  — encrypted token storage, one row per channel.
--                      Plaintext tokens never live on disk; the wrapper is
--                      decrypted only by `DbChannelStore::reveal_token`
--                      which the per-bot worker calls at startup.
--
--   tenant_data_keys — per-tenant DEK wrapped under the server master KEK
--                      (the TokenCipher key).  Lazy-created on first bot
--                      registration.  Rotating a tenant's DEK re-wraps
--                      every `channel_secrets` row for that tenant.

CREATE TABLE IF NOT EXISTS channels (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    channel_type TEXT NOT NULL,
    chat_id TEXT,
    purpose TEXT,
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'paused', 'errored')),
    agent TEXT,
    workspace_path TEXT,
    model TEXT,
    config_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_channels_tenant ON channels(tenant_id);
CREATE INDEX IF NOT EXISTS idx_channels_status ON channels(status);
CREATE INDEX IF NOT EXISTS idx_channels_tenant_type ON channels(tenant_id, channel_type);

CREATE TABLE IF NOT EXISTS channel_secrets (
    channel_id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    nonce BLOB NOT NULL,
    ciphertext BLOB NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY (channel_id) REFERENCES channels(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_channel_secrets_tenant ON channel_secrets(tenant_id);

CREATE TABLE IF NOT EXISTS tenant_data_keys (
    tenant_id TEXT PRIMARY KEY,
    wrapped_dek_nonce BLOB NOT NULL,
    wrapped_dek_ciphertext BLOB NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
