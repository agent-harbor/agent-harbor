-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model. Integers are `bigint` so both backends decode every
-- count and flag as i64.
--
-- Hosted posture (Hosted-Tenant-Isolation.md): the relations are keyed by
-- user, with no tenant column, so they fall outside the tenant-column
-- predicate. No hosted serving path reads or writes them in this version:
-- the badge endpoints that will (badge milestone M4) must converge them as
-- user-scoped relations before they are mounted on the hosted plane.

CREATE TABLE user_telemetry_badge_configs (
    user_id                        text NOT NULL,
    enabled                        bigint DEFAULT 0 NOT NULL,
    handle                         text,
    default_window                 text DEFAULT '7d'::text NOT NULL,
    default_theme                  text DEFAULT 'dark'::text NOT NULL,
    require_forge_verified_commits bigint DEFAULT 0 NOT NULL,
    expose_project_and_repo_counts bigint DEFAULT 0 NOT NULL,
    expose_token_counts            bigint DEFAULT 0 NOT NULL,
    expose_token_breakdown         bigint DEFAULT 0 NOT NULL,
    expose_agent_families          bigint DEFAULT 0 NOT NULL,
    expose_autonomous_sessions     bigint DEFAULT 0 NOT NULL,
    expose_prevented_halts         bigint DEFAULT 0 NOT NULL,
    expose_deep_research           bigint DEFAULT 0 NOT NULL,
    expose_git_throughput          bigint DEFAULT 0 NOT NULL,
    expose_codebase_totals         bigint DEFAULT 0 NOT NULL,
    revision                       bigint DEFAULT 1 NOT NULL,
    updated_at                     text NOT NULL,
    CONSTRAINT user_telemetry_badge_configs_pkey PRIMARY KEY (user_id),
    CONSTRAINT user_telemetry_badge_configs_handle_key UNIQUE (handle),
    CONSTRAINT user_telemetry_badge_configs_flags_check CHECK (
        enabled IN (0, 1)
        AND require_forge_verified_commits IN (0, 1)
        AND expose_project_and_repo_counts IN (0, 1)
        AND expose_token_counts IN (0, 1)
        AND expose_token_breakdown IN (0, 1)
        AND expose_agent_families IN (0, 1)
        AND expose_autonomous_sessions IN (0, 1)
        AND expose_prevented_halts IN (0, 1)
        AND expose_deep_research IN (0, 1)
        AND expose_git_throughput IN (0, 1)
        AND expose_codebase_totals IN (0, 1)
    ),
    CONSTRAINT user_telemetry_badge_configs_default_window_check
        CHECK (default_window IN ('7d', '30d', '90d')),
    CONSTRAINT user_telemetry_badge_configs_default_theme_check
        CHECK (default_theme IN ('dark', 'light'))
);

CREATE TABLE badge_attributed_commits (
    user_id             text NOT NULL,
    repo_fingerprint    text NOT NULL,
    commit_sha          text NOT NULL,
    patch_id_sha256     text,
    project_fingerprint text NOT NULL,
    first_session_id    text NOT NULL,
    first_observed_at   bigint NOT NULL,
    last_observed_at    bigint NOT NULL,
    lines_added         bigint NOT NULL,
    lines_removed       bigint NOT NULL,
    doc_lines_delta     bigint NOT NULL,
    CONSTRAINT badge_attributed_commits_pkey
        PRIMARY KEY (user_id, repo_fingerprint, commit_sha)
);

CREATE UNIQUE INDEX idx_badge_attributed_commits_patch
    ON badge_attributed_commits USING btree (user_id, repo_fingerprint, patch_id_sha256)
    WHERE patch_id_sha256 IS NOT NULL;

CREATE TABLE badge_attributed_prs (
    user_id                 text NOT NULL,
    repo_fingerprint        text NOT NULL,
    forge_kind              text NOT NULL,
    pr_number               bigint NOT NULL,
    first_session_id        text NOT NULL,
    latest_head_sha         text,
    latest_head_observed_at bigint,
    status                  text NOT NULL,
    forge_verified          bigint DEFAULT 0 NOT NULL,
    opened_at               bigint,
    merged_at               bigint,
    CONSTRAINT badge_attributed_prs_pkey
        PRIMARY KEY (user_id, repo_fingerprint, forge_kind, pr_number),
    CONSTRAINT badge_attributed_prs_forge_kind_check
        CHECK (forge_kind IN ('github', 'gitlab', 'gitea', 'other')),
    CONSTRAINT badge_attributed_prs_pr_number_check CHECK (pr_number > 0),
    CONSTRAINT badge_attributed_prs_status_check CHECK (status IN ('opened', 'merged')),
    CONSTRAINT badge_attributed_prs_forge_verified_check CHECK (forge_verified IN (0, 1))
);

CREATE TABLE badge_user_rollups (
    user_id         text NOT NULL,
    bucket_start    bigint NOT NULL,
    config_revision bigint NOT NULL,
    rollup          text NOT NULL,
    computed_at     text NOT NULL,
    CONSTRAINT badge_user_rollups_pkey PRIMARY KEY (user_id)
);
