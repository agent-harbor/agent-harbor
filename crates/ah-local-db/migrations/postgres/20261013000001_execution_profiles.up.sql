-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Published execution profile revisions and the bindings that pin them
-- (specs/Execution-Profiles.md "Configuration and revisions"; campaign
-- milestone WA4). The PostgreSQL half of the SQLite migration of the same
-- version; see that file for the model.
--
-- * `execution_profile_revisions` is immutable: `revision` is the content
--   address of `document`, and a trigger refuses UPDATE and DELETE from any
--   writer, the table owner included (a trigger-only invariant: a revision a
--   binding pinned must not change under it, whoever writes).
-- * `execution_profile_binding_revisions` is append-only the same way.
-- * `team_key` is '' for organization-level rows (a sentinel, so primary keys
--   compare it as a value).
--
-- Hosted posture (Hosted-Tenant-Isolation.md): every row belongs to one
-- organization, so `ah-migrate` converges the three relations to the forced
-- tenant floor on `org_id` and grants the request role SELECT and INSERT
-- only. Nothing hosted updates or deletes a revision, a binding or a binding
-- revision; activation appends a binding revision.

CREATE FUNCTION execution_profile_history_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    RAISE EXCEPTION '% rows are immutable', TG_TABLE_NAME;
END;
$$;

CREATE TABLE execution_profile_revisions (
    org_id         text NOT NULL,
    team_key       text DEFAULT ''::text NOT NULL,
    revision       text NOT NULL,
    profile_name   text NOT NULL,
    schema_version integer NOT NULL,
    document       text NOT NULL,
    published_by   text NOT NULL,
    published_at   text NOT NULL,
    CONSTRAINT execution_profile_revisions_pkey PRIMARY KEY (org_id, team_key, revision),
    CONSTRAINT execution_profile_revisions_revision_check
        CHECK (revision LIKE 'sha256:%' AND length(revision) = 71),
    CONSTRAINT execution_profile_revisions_profile_name_check CHECK (length(profile_name) > 0),
    CONSTRAINT execution_profile_revisions_schema_version_check CHECK (schema_version >= 1)
);

CREATE INDEX idx_execution_profile_revisions_name
    ON execution_profile_revisions USING btree (org_id, team_key, profile_name, published_at);

CREATE TRIGGER execution_profile_revisions_immutable
    BEFORE DELETE OR UPDATE ON execution_profile_revisions
    FOR EACH ROW EXECUTE FUNCTION execution_profile_history_immutable();

CREATE TABLE execution_profile_bindings (
    org_id        text NOT NULL,
    binding_id    text NOT NULL,
    team_key      text DEFAULT ''::text NOT NULL,
    consumer_kind text NOT NULL,
    consumer_id   text NOT NULL,
    profile_name  text NOT NULL,
    created_by    text NOT NULL,
    created_at    text NOT NULL,
    CONSTRAINT execution_profile_bindings_pkey PRIMARY KEY (org_id, binding_id),
    CONSTRAINT execution_profile_bindings_team_key UNIQUE (org_id, binding_id, team_key),
    CONSTRAINT execution_profile_bindings_consumer_key
        UNIQUE (org_id, team_key, consumer_kind, consumer_id),
    CONSTRAINT execution_profile_bindings_consumer_kind_check CHECK (consumer_kind = ANY (ARRAY[
        'trigger'::text, 'schedule'::text, 'delegated-agent'::text, 'persistent-agent'::text,
        'conversation'::text, 'workflow'::text])),
    CONSTRAINT execution_profile_bindings_profile_name_check CHECK (length(profile_name) > 0)
);

CREATE TABLE execution_profile_binding_revisions (
    org_id           text NOT NULL,
    binding_id       text NOT NULL,
    binding_revision bigint NOT NULL,
    team_key         text NOT NULL,
    profile_revision text NOT NULL,
    recorded_by      text NOT NULL,
    recorded_at      text NOT NULL,
    CONSTRAINT execution_profile_binding_revisions_pkey
        PRIMARY KEY (org_id, binding_id, binding_revision),
    CONSTRAINT execution_profile_binding_revisions_binding_revision_check
        CHECK (binding_revision >= 1),
    CONSTRAINT execution_profile_binding_revisions_binding_fkey
        FOREIGN KEY (org_id, binding_id, team_key)
        REFERENCES execution_profile_bindings(org_id, binding_id, team_key),
    CONSTRAINT execution_profile_binding_revisions_revision_fkey
        FOREIGN KEY (org_id, team_key, profile_revision)
        REFERENCES execution_profile_revisions(org_id, team_key, revision)
);

CREATE INDEX idx_execution_profile_binding_revisions_profile
    ON execution_profile_binding_revisions USING btree (org_id, team_key, profile_revision);

CREATE TRIGGER execution_profile_binding_revisions_immutable
    BEFORE DELETE OR UPDATE ON execution_profile_binding_revisions
    FOR EACH ROW EXECUTE FUNCTION execution_profile_history_immutable();
