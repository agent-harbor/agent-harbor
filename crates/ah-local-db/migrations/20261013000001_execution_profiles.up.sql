-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Published execution profile revisions and the bindings that pin them
-- (specs/Execution-Profiles.md "Configuration and revisions"; campaign
-- milestone WA4).
--
-- Profiles themselves are configuration (`[execution-profiles.<name>]`, in
-- files and in the `execution-profiles` fragment of the database layers).
-- Publication stores a profile's normalized definition as an immutable,
-- content-addressed revision, and a durable binding (a trigger, a schedule, a
-- persistent agent) pins one. Editing the profile's configuration changes
-- nothing here: the edit is a draft until it is published and a binding is
-- moved to it, which appends a binding revision.
--
-- * `execution_profile_revisions`: `revision` is `sha256:` of the RFC 8785
--   canonical JSON of `document` (verified when a revision is read back).
--   `team_key` is the owning team, or '' for an organization-level revision
--   (a sentinel rather than NULL, so the primary key compares it as a value).
--   The same definition published by two teams is two rows: a team never
--   learns that another team published something by finding its digest.
--   Rows are immutable and never deleted: the triggers refuse UPDATE and
--   DELETE from any writer (a binding revision may reference any of them).
-- * `execution_profile_bindings`: one consumer's binding to a profile, by
--   name; `(consumer_kind, consumer_id)` identifies the consumer within its
--   organization and team.
-- * `execution_profile_binding_revisions`: the binding's history, append-only.
--   Binding revision n+1 is inserted only by the writer that read n (the
--   primary key refuses a second n+1), and each references a published
--   revision of the binding's own organization and team. The current pin is
--   the highest binding revision.

CREATE TABLE execution_profile_revisions (
    org_id         TEXT NOT NULL,
    team_key       TEXT NOT NULL DEFAULT '',
    revision       TEXT NOT NULL CHECK (revision LIKE 'sha256:%' AND length(revision) = 71),
    profile_name   TEXT NOT NULL CHECK (length(profile_name) > 0),
    schema_version INTEGER NOT NULL CHECK (schema_version >= 1),
    document       TEXT NOT NULL,
    published_by   TEXT NOT NULL,
    published_at   TEXT NOT NULL,
    PRIMARY KEY (org_id, team_key, revision)
);

CREATE INDEX idx_execution_profile_revisions_name
    ON execution_profile_revisions(org_id, team_key, profile_name, published_at);

CREATE TRIGGER execution_profile_revisions_no_update
BEFORE UPDATE ON execution_profile_revisions
BEGIN
    SELECT RAISE(ABORT, 'published execution profile revisions are immutable');
END;

CREATE TRIGGER execution_profile_revisions_no_delete
BEFORE DELETE ON execution_profile_revisions
BEGIN
    SELECT RAISE(ABORT, 'published execution profile revisions are immutable');
END;

CREATE TABLE execution_profile_bindings (
    org_id        TEXT NOT NULL,
    binding_id    TEXT NOT NULL,
    team_key      TEXT NOT NULL DEFAULT '',
    consumer_kind TEXT NOT NULL CHECK (consumer_kind IN
        ('trigger', 'schedule', 'delegated-agent', 'persistent-agent', 'conversation', 'workflow')),
    consumer_id   TEXT NOT NULL,
    profile_name  TEXT NOT NULL CHECK (length(profile_name) > 0),
    created_by    TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    PRIMARY KEY (org_id, binding_id),
    UNIQUE (org_id, binding_id, team_key),
    UNIQUE (org_id, team_key, consumer_kind, consumer_id)
);

CREATE TABLE execution_profile_binding_revisions (
    org_id           TEXT NOT NULL,
    binding_id       TEXT NOT NULL,
    binding_revision INTEGER NOT NULL CHECK (binding_revision >= 1),
    team_key         TEXT NOT NULL,
    profile_revision TEXT NOT NULL,
    recorded_by      TEXT NOT NULL,
    recorded_at      TEXT NOT NULL,
    PRIMARY KEY (org_id, binding_id, binding_revision),
    FOREIGN KEY (org_id, binding_id, team_key)
        REFERENCES execution_profile_bindings(org_id, binding_id, team_key),
    FOREIGN KEY (org_id, team_key, profile_revision)
        REFERENCES execution_profile_revisions(org_id, team_key, revision)
);

CREATE INDEX idx_execution_profile_binding_revisions_profile
    ON execution_profile_binding_revisions(org_id, team_key, profile_revision);

CREATE TRIGGER execution_profile_binding_revisions_no_update
BEFORE UPDATE ON execution_profile_binding_revisions
BEGIN
    SELECT RAISE(ABORT, 'execution profile binding revisions are append-only');
END;

CREATE TRIGGER execution_profile_binding_revisions_no_delete
BEFORE DELETE ON execution_profile_binding_revisions
BEGIN
    SELECT RAISE(ABORT, 'execution profile binding revisions are append-only');
END;
