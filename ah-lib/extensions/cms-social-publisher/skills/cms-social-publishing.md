---
name: cms-social-publishing
description: Read posts, the publishing queue and engagement on WordPress.com (each WordPress.com read is approved by a person), Webflow, X and LinkedIn through the cms-social-publisher connector, render local previews into the workspace, and propose live publication for approval. Use when a marketing task drafts, schedules or reviews published content.
---

# CMS and social publishing

This skill is the publishing step of the `marketing-operations` loop. The
connector's MCP server is `cms-social`; every call goes through the
Connector Tool Gateway. Nothing is published without a human approval.

## Read

| Need                                    | Tool                                                    |
| --------------------------------------- | ------------------------------------------------------- |
| WordPress.com posts and scheduled queue | `wordpress.posts.list` (`status`: `future`), a proposal |
| Webflow CMS items                       | `webflow.items.list`                                    |
| X posts and engagement                  | `x.posts.list`                                          |
| LinkedIn posts                          | `linkedin.posts.list`                                   |

**Every WordPress.com call is a proposal, reads included.** WordPress.com
has no read-only scope, so your session holds no WordPress.com credential:
`wordpress.posts.list` is a `publication.approve` proposal that the server
runs once it is approved. Under the default `standard` policy a person
approves it; a workspace policy that lets this read run unattended settles it
itself. Ask for exactly what the
task needs (one site, one `status`, one page), in as few calls as you can,
and say in your reply which approvals you are waiting on. A held call answers
`{"status": "proposal_queued", "proposal_id": ..., "artifact_path": ...}` at
once. Once it is approved and run, its posts are in the proposal's execution
receipt: `ah proposals show <proposal_id> --json` prints it whole
(`execution.receipt.response.result.structuredContent`, while
`execution.state` is `executed`), and the `## Execution receipt` section of
the file at `artifact_path` (under
`departments/marketing/inbox/wordpress/reads/`) carries it too, cut at
16 KiB. A proposal still `pending` has not run; a `rejected` one never will. One whose `execution.state` is `failed` or
`ambiguous` returned no data: report that source as not read (propose the read again
when the failure says it can be retried), never as empty. A pull that needs several
reads is complete only when every one of them is `executed`.
The Webflow, X and LinkedIn reads answer at once.

Save each pull (for WordPress.com, the `structuredContent` of the executed
read) as JSON under `${options.artifact_inbox_dir}/`, and feed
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
