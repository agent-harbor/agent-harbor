-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (inbound agent policies and the audit of the sessions
-- they launch). Integers are `bigint`, the type the SQLite INTEGER values
-- decode to through the `Any` driver.
--
-- Hosted posture (Hosted-Tenant-Isolation.md, class U): no hosted serving
-- path reads or writes these tables yet (the policy routes come with the
-- configuration surface, a later milestone); `ah-migrate` converges them to
-- the forced tenant floor on `org_id` with no serving principal holding any
-- authority on them.

CREATE TABLE inbound_agent_policies (
    id                text NOT NULL,
    org_id            text NOT NULL,
    name              text NOT NULL,
    channel_type      text,
    install_id        bigint,
    conversation_kind text,
    binding_state     text,
    grant_tier        text,
    message_kind      text,
    input_mode        text,
    speaker_state     text,
    endpoint_id       text,
    priority          bigint NOT NULL DEFAULT 0,
    template          text NOT NULL,
    version           bigint NOT NULL DEFAULT 1,
    built_in          bigint NOT NULL DEFAULT 0,
    created_by        text NOT NULL,
    updated_at        text NOT NULL,
    CONSTRAINT inbound_agent_policies_pkey PRIMARY KEY (id),
    CONSTRAINT inbound_agent_policies_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT inbound_agent_policies_org_name_key UNIQUE (org_id, name),
    CONSTRAINT inbound_agent_policies_install_fkey FOREIGN KEY (install_id) REFERENCES chat_org_installs (id),
    CONSTRAINT inbound_agent_policies_version_check CHECK (version >= 1),
    CONSTRAINT inbound_agent_policies_built_in_check CHECK (built_in IN (0, 1))
);

CREATE TABLE inbound_session_audit (
    id                  text NOT NULL,
    org_id              text NOT NULL,
    inbound_event_id    text NOT NULL,
    policy_id           text NOT NULL,
    policy_version      bigint NOT NULL,
    resolved_binding    text,
    resolved_grant_tier text,
    session_id          text,
    decision            text NOT NULL,
    created_at          text NOT NULL,
    CONSTRAINT inbound_session_audit_pkey PRIMARY KEY (id),
    CONSTRAINT inbound_session_audit_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT inbound_session_audit_decision_check
        CHECK (decision IN ('launched', 'declined', 'deferred_to_manager'))
);

CREATE INDEX inbound_session_audit_org_event ON inbound_session_audit (org_id, inbound_event_id);
