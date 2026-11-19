// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hosted resolvers by which a forge webhook delivery finds its
//! `chat_org_installs` row before any organization is known
//! (`specs/Hosted-Tenant-Isolation.md`, "Design rules for hosted data access"
//! rule 4, and `specs/External-Conversation-Routing.md`, "Webhook receivers").
//!
//! On the real-hosted plane `chat_org_installs` is under the forced tenant
//! floor, and a webhook delivery carries no signed organization context, so the
//! request login cannot read the relation to find the install a delivery
//! belongs to. Each delivery shape therefore resolves through a SECURITY
//! DEFINER function keyed by an id the forge itself proves, returning only the
//! install's id and organization; the handler then reads the install in that
//! organization's signed transaction.
//!
//! * GitHub (operator decision 2026-11-18): the App has one App-level webhook
//!   URL for every installation, so the delivery names its installation only
//!   in the signed payload. The handler verifies the App-level
//!   `X-Hub-Signature-256` HMAC first; only then does it resolve by the
//!   payload's `installation.id` through
//!   [`HOSTED_GITHUB_INSTALL_RESOLVER_FUNCTION`], which returns every active
//!   install linking that installation (one per organization that linked it).
//!   The App signature is the proof that the id is GitHub's, so this is never
//!   a lookup by a token alone.
//! * GitLab (operator decision 2026-11-17, option (a)): the server registers
//!   each install's hook with the URL
//!   `/api/v1/chat/gitlab/webhook/{install_id}/{secret}`, and
//!   [`HOSTED_GITLAB_INSTALL_RESOLVER_FUNCTION`] resolves the pair, as the
//!   share permalink resolver resolves `(session_id, token)`.
//!
//! ah-migrate converges both functions, and the owner-only SELECT policy
//! [`HOSTED_CHAT_INSTALL_RESOLVER_POLICY`] they read through; the real-hosted
//! boot check in ah-rest-server refuses startup when their hardening drifts.

/// The SELECT-only policy through which the resolvers' owner (the NOLOGIN
/// platform schema owner) reads `chat_org_installs` without an organization
/// context. It applies to that role alone, never to the request role.
pub const HOSTED_CHAT_INSTALL_RESOLVER_POLICY: &str = "ah_owner_chat_install_resolver";

/// The resolvers' result type as `pg_get_function_result` prints it: the
/// install's id and organization only. Neither the metadata (with its secrets
/// and tokens) nor any forge name is returned.
pub const HOSTED_CHAT_INSTALL_RESOLVER_RESULT: &str = "TABLE(install_id bigint, org_id text)";

/// The resolvers' pinned `search_path` (`pg_catalog` first, so no object in
/// `public` can shadow a built-in operator or function in their bodies).
pub const HOSTED_CHAT_INSTALL_RESOLVER_SEARCH_PATH: &str = "pg_catalog, public";

/// Name of the GitHub delivery resolver, keyed by the forge installation id.
pub const HOSTED_GITHUB_INSTALL_RESOLVER_FUNCTION: &str = "chat_install_for_github_installation";

/// The GitHub resolver's argument list as `pg_get_function_arguments` prints
/// it.
pub const HOSTED_GITHUB_INSTALL_RESOLVER_ARGUMENTS: &str = "p_installation_id bigint";

/// The GitHub resolver's argument types, as `DROP`/`GRANT` name them.
pub const HOSTED_GITHUB_INSTALL_RESOLVER_ARGUMENT_TYPES: &str = "bigint";

/// The GitHub resolver's exact SQL body. It returns every active GitHub
/// install whose `install_metadata.installation_id` is the delivery's, one row
/// per install, in install id order: when several organizations' installs link
/// the same forge installation, the delivery is processed once per
/// organization, each in that organization's own signed transaction, and the
/// rows each organization holds decide what the delivery changes (operator
/// decision 2026-11-18, "apply in each, rows decide";
/// `specs/External-Conversation-Routing.md`, "Webhook receivers"). The
/// metadata is JSON the server writes; a row whose metadata is not JSON makes
/// the call fail, which the caller answers as an unresolved delivery.
pub const HOSTED_GITHUB_INSTALL_RESOLVER_BODY: &str = "
    SELECT install_row.id, install_row.org_id
    FROM public.chat_org_installs AS install_row
    WHERE install_row.channel_type = 'github'
      AND install_row.revoked_at IS NULL
      AND (install_row.install_metadata::jsonb ->> 'installation_id')
          = p_installation_id::text
    ORDER BY install_row.id
";

/// Name of the GitLab delivery resolver, keyed by the install id and the
/// routing secret of the hook URL.
pub const HOSTED_GITLAB_INSTALL_RESOLVER_FUNCTION: &str = "chat_install_for_gitlab_webhook";

/// The GitLab resolver's argument list as `pg_get_function_arguments` prints
/// it.
pub const HOSTED_GITLAB_INSTALL_RESOLVER_ARGUMENTS: &str = "p_install_id bigint, p_secret text";

/// The GitLab resolver's argument types, as `DROP`/`GRANT` name them.
pub const HOSTED_GITLAB_INSTALL_RESOLVER_ARGUMENT_TYPES: &str = "bigint, text";

/// The GitLab resolver's exact SQL body. It returns the install only when
/// BOTH its id and its non-empty routing secret
/// (`install_metadata.webhook_secret`) match an active GitLab install, so an
/// id alone or a secret alone resolves nothing. Plain equality is used: SQL
/// has no constant-time comparison, and the caller compares the secret again
/// in constant time once it has read the install in its organization's
/// transaction.
pub const HOSTED_GITLAB_INSTALL_RESOLVER_BODY: &str = "
    SELECT install_row.id, install_row.org_id
    FROM public.chat_org_installs AS install_row
    WHERE install_row.id = p_install_id
      AND install_row.channel_type = 'gitlab'
      AND install_row.revoked_at IS NULL
      AND p_secret <> ''
      AND (install_row.install_metadata::jsonb ->> 'webhook_secret') = p_secret
";
