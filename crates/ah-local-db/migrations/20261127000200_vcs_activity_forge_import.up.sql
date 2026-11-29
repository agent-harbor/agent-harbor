-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- What the VCS activity metrics forge import asked each forge, and when
-- (specs/VCS-Activity-Metrics.md "Forge import"; milestone VAM-M4).
--
-- One row per forge (its host: `github.com`, `gitlab.com`) and subject:
--
-- * `self`, subject '': the authenticated user's own account and verified
--   emails, asked again once a day;
-- * `email`, subject the normalized email: the account of an email a pass
--   could not resolve; `not_found` (the forge names no account, or the
--   sample commit is not readable) is asked again after 30 days, `found`
--   never (the email is then a feature of the registry);
-- * `keys`, subject the forge account (`github:<id>`): the account's public
--   signing keys, asked again once a day.
--
-- The features the import found are rows of `vcs_author_features` with
-- source `forge` (migration 20261127000100). A rate-limited or failed
-- request records nothing, so its subject is asked at the next run.
--
-- Private data of the local daemon. The key leads with `org_id` (the default
-- tenant: the registry spans the daemon's organizations).

CREATE TABLE vcs_forge_lookups (
    org_id TEXT NOT NULL,
    forge TEXT NOT NULL CHECK (length(forge) BETWEEN 1 AND 253),
    kind TEXT NOT NULL CHECK (kind IN ('self', 'email', 'keys')),
    subject TEXT NOT NULL CHECK (length(subject) <= 320),
    looked_up_at INTEGER NOT NULL,
    outcome TEXT NOT NULL CHECK (outcome IN ('found', 'not_found')),
    PRIMARY KEY (org_id, forge, kind, subject)
);
