# cms-social-publisher — Agent Harbor Extension

The built-in CMS & social publishing connector
([Department SaaS Connectors](../../../specs/Department-SaaS-Connectors.md),
"Marketing, Growth & CRM Connectors"). It gives a marketing agent existing
posts and the scheduled queue (WordPress.com), CMS collection items
(Webflow), posts with engagement (X, LinkedIn) and local previews, and lets
it _propose_ live publication for human approval.

Every WordPress.com call, a read included, is a proposal a person approves.
WordPress.com's one `posts` scope both reads and manages posts, so a
WordPress.com sign-in in the agent's session could also publish; the session
therefore holds no WordPress.com credential at all, and the server runs each
approved call with its own sign-in. Webflow, X and LinkedIn reads run
without approval, with read-only session credentials.

## Contents

- `extension.toml` — the connector manifest: the `cms-social` MCP server
  (`ah-mcp-connector cms-social --mode <access_mode>`), the session
  credentials of Webflow, X and LinkedIn, one executor credential per
  provider and the `[connector_policy]` tool tiers.
- `skills/cms-social-publishing.md` — how the agent drafts, previews and
  proposes.

## Tool tiers

| Tier                | Tools                                                                                                                                                       |
| ------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Read-only           | `webflow.items.list`, `x.posts.list`, `linkedin.posts.list`, `cms.preview.render` (local, no network)                                                       |
| Write-gated (reads) | `wordpress.posts.list`, the posts and the scheduled queue (`publication.approve`, no amount; proposals under `departments/marketing/inbox/wordpress/reads`) |
| Write-gated         | WordPress.com publish, Webflow item publish, X post, LinkedIn post (all `publication.approve`)                                                              |
| Forbidden           | deleting posts, items, collections or sites on any provider                                                                                                 |

The credentials are sent only to `public-api.wordpress.com`,
`api.webflow.com`, `api.x.com` and `api.linkedin.com`, each to its own.

## Setup

```sh
ah credentials add --service webflow --credential webflow-site-token --kind bearer_token --egress-host api.webflow.com
ah credentials add --service x --credential x-oauth --kind oauth_subscription --client-id <ID> --egress-host api.x.com
ah credentials add --service linkedin --credential linkedin-oauth --kind oauth_subscription --client-id <ID> --egress-host api.linkedin.com
ah credentials add --service wordpress-com --credential wordpress-com-write-oauth --kind oauth_subscription --client-id <ID> --egress-host public-api.wordpress.com
ah credentials add --service webflow --credential webflow-write-token --kind bearer_token --egress-host api.webflow.com
ah credentials add --service x --credential x-write-oauth --kind oauth_subscription --client-id <ID> --egress-host api.x.com
ah credentials add --service linkedin --credential linkedin-write-oauth --kind oauth_subscription --client-id <ID> --egress-host api.linkedin.com
```

## Current limits

- Ghost and self-hosted WordPress are not served: their API host differs per
  site, and a per-tenant host is pending approval. Bluesky is not served.
- A launch needs the three session credentials (Webflow, X and LinkedIn),
  and is refused while they would reach the sandbox in cleartext (milestone
  M7d). The four `-write-` credentials are the write scopes only the server's
  executor of an approved proposal receives, never the session (M7e); an
  approved publication runs with them, once, in a fresh sandbox (milestone
  M5). `wordpress-com-write-oauth` is the only WordPress.com sign-in.
- An approved WordPress.com read runs the same way, with
  `wordpress-com-write-oauth`, and its posts come back in the proposal's
  execution receipt: in the proposal file under
  `departments/marketing/inbox/wordpress/reads/` (the answer cut at 16 KiB)
  and whole in `ah proposals show <id> --json`. With `access_mode` set to
  `read-only`, WordPress.com is not served at all.
- The credential status card in the WebUI lists the executor credentials
  beside the session ones, each marked with its role, and shows _Needs Setup_
  while one is not sealed, `wordpress-com-write-oauth` included.
- Staging drafts on a CMS (`wordpress.posts.create_draft`,
  `webflow.items.create_draft`) are not offered: whether a staging draft
  needs approval is still to be decided, so the tools are in no tier and are
  refused.
- The post-publish engagement poll is not declared yet.
