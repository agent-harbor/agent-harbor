-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Public telemetry badges (specs/Public-Telemetry-Badges.md, milestone M2):
-- a user's badge settings, the per-user deduplicated attribution ledger, and
-- the materialized per-user rollup. Every table is keyed by the owning user
-- (`tasks.created_by_user_id`, the per-user attribution key), not by an
-- organization: a badge is one person's, across every organization their
-- sessions ran in.
--
-- `repo_fingerprint` and `project_fingerprint` are unsalted hashes of
-- guessable names ("Privacy & Redaction Rules", item 4): private data, kept
-- here only as deduplication and counting keys and never served publicly.

-- A user's badge settings ("Configuration Schema"). A user with no row has
-- the default configuration: disabled, every category hidden. Booleans are
-- 0/1. `revision` grows with every save, so a materialized rollup knows which
-- settings it was computed under.
CREATE TABLE user_telemetry_badge_configs (
    user_id TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0, 1)),
    -- The public handle the badge URL names; unique among users who chose one.
    handle TEXT UNIQUE,
    default_window TEXT NOT NULL DEFAULT '7d'
        CHECK (default_window IN ('7d', '30d', '90d')),
    default_theme TEXT NOT NULL DEFAULT 'dark'
        CHECK (default_theme IN ('dark', 'light')),
    require_forge_verified_commits INTEGER NOT NULL DEFAULT 0
        CHECK (require_forge_verified_commits IN (0, 1)),
    expose_project_and_repo_counts INTEGER NOT NULL DEFAULT 0
        CHECK (expose_project_and_repo_counts IN (0, 1)),
    expose_token_counts INTEGER NOT NULL DEFAULT 0 CHECK (expose_token_counts IN (0, 1)),
    expose_token_breakdown INTEGER NOT NULL DEFAULT 0 CHECK (expose_token_breakdown IN (0, 1)),
    expose_agent_families INTEGER NOT NULL DEFAULT 0 CHECK (expose_agent_families IN (0, 1)),
    expose_autonomous_sessions INTEGER NOT NULL DEFAULT 0
        CHECK (expose_autonomous_sessions IN (0, 1)),
    expose_prevented_halts INTEGER NOT NULL DEFAULT 0 CHECK (expose_prevented_halts IN (0, 1)),
    expose_deep_research INTEGER NOT NULL DEFAULT 0 CHECK (expose_deep_research IN (0, 1)),
    expose_git_throughput INTEGER NOT NULL DEFAULT 0 CHECK (expose_git_throughput IN (0, 1)),
    expose_codebase_totals INTEGER NOT NULL DEFAULT 0 CHECK (expose_codebase_totals IN (0, 1)),
    revision INTEGER NOT NULL DEFAULT 1,
    updated_at TEXT NOT NULL
);

-- The per-user commit ledger ("Commit & PR Deduplication Ledger"): one row
-- per commit a user's Agent Harbor sessions created, however many sessions
-- recorded it. The primary key deduplicates the same commit id; the partial
-- unique index deduplicates the same change under a new id (a rebase or
-- cherry-pick within one repository), whose row then moves to the newest id
-- without counting its lines again. Times are Unix seconds; the rollup
-- windows count a commit at `first_observed_at`.
CREATE TABLE badge_attributed_commits (
    user_id TEXT NOT NULL,
    repo_fingerprint TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    patch_id_sha256 TEXT,
    project_fingerprint TEXT NOT NULL,
    first_session_id TEXT NOT NULL,
    first_observed_at INTEGER NOT NULL,
    last_observed_at INTEGER NOT NULL,
    lines_added INTEGER NOT NULL,
    lines_removed INTEGER NOT NULL,
    doc_lines_delta INTEGER NOT NULL,
    PRIMARY KEY (user_id, repo_fingerprint, commit_sha)
);

CREATE UNIQUE INDEX idx_badge_attributed_commits_patch
    ON badge_attributed_commits(user_id, repo_fingerprint, patch_id_sha256)
    WHERE patch_id_sha256 IS NOT NULL;

-- The per-user request ledger: one row per pull/merge request a user's
-- sessions opened or merged. `status` is `opened` | `merged`;
-- `forge_verified` is set by forge webhook confirmation (milestone M3).
CREATE TABLE badge_attributed_prs (
    user_id TEXT NOT NULL,
    repo_fingerprint TEXT NOT NULL,
    forge_kind TEXT NOT NULL CHECK (forge_kind IN ('github', 'gitlab', 'gitea', 'other')),
    pr_number INTEGER NOT NULL CHECK (pr_number > 0),
    first_session_id TEXT NOT NULL,
    latest_head_sha TEXT,
    latest_head_observed_at INTEGER,
    status TEXT NOT NULL CHECK (status IN ('opened', 'merged')),
    forge_verified INTEGER NOT NULL DEFAULT 0 CHECK (forge_verified IN (0, 1)),
    opened_at INTEGER,
    merged_at INTEGER,
    PRIMARY KEY (user_id, repo_fingerprint, forge_kind, pr_number)
);

-- The materialized per-user rollup ("Rate Limiting & Pre-Computed
-- Materialization"): at most one row per user, computed at the start of a
-- 5-minute bucket (`bucket_start`, Unix seconds) under the settings revision
-- `config_revision`, and deleted when the user saves their settings. `rollup`
-- is the JSON of `ah_analytics::UserBadgeRollup`: aggregate counts only, no
-- fingerprint, commit id or session id.
CREATE TABLE badge_user_rollups (
    user_id TEXT PRIMARY KEY,
    bucket_start INTEGER NOT NULL,
    config_revision INTEGER NOT NULL,
    rollup TEXT NOT NULL,
    computed_at TEXT NOT NULL
);
