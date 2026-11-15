---
name: cms-social-publishing
description: Read posts, the publishing queue and engagement on WordPress.com, Webflow, X and LinkedIn through the cms-social-publisher connector, render local previews into the workspace, and propose live publication for approval. Use when a marketing task drafts, schedules or reviews published content.
---

# CMS and social publishing

This skill is the publishing step of the `marketing-operations` loop. The
connector's MCP server is `cms-social`; every call goes through the
Connector Tool Gateway. Nothing is published without a human approval.

## Read

| Need                                    | Tool                                        |
| --------------------------------------- | ------------------------------------------- |
| WordPress.com posts and scheduled queue | `wordpress.posts.list` (`status`: `future`) |
| Webflow CMS items                       | `webflow.items.list`                        |
| X posts and engagement                  | `x.posts.list`                              |
| LinkedIn posts                          | `linkedin.posts.list`                       |

Save each pull as JSON under `${options.artifact_inbox_dir}/`, and feed
engagement outcomes back into the marketing knowledge base.

## Draft and preview

Write the draft in the workspace first. `cms.preview.render` renders it
locally (escaped HTML for `wordpress` and `webflow`, the text and its length
against the limit for `x` and `linkedin`) and sends nothing; save the
preview beside the draft for review. Every outward claim cites the
workspace's evidence-tagged knowledge base.

## Propose

Publishing (`wordpress.posts.publish`, `webflow.items.publish`,
`x.posts.create`, `linkedin.posts.create`) is **write-gated**: calling one returns `proposal_queued` and a proposal under
`departments/marketing/outbox/` for a `publication.approve` approver. Never
delete a post: those tools are refused. Uploading a staging draft to a CMS
is not offered yet; keep the draft and its preview in the workspace.
