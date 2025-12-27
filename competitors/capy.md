# Capy (`capy.ai`) — Competitor Notes

<!-- cspell:ignore Capy capy Ashby Scrapybara scrapybara codecapy llms Nalin Semwal -->

Sources inspected (fetched `2025-12-13`):

- Launch tweet (`https://x.com/capydotai/status/1963636503168328005`)
- Marketing site + pricing (`https://capy.ai/`, also `https://scout.new/` → redirect)
- Terms + privacy (`https://capy.ai/terms-and-conditions`, `https://capy.ai/privacy-policy`)
- Hiring page (Ashby) (`https://jobs.ashbyhq.com/capy`) + postings
  - Founding Engineer (`https://jobs.ashbyhq.com/capy/4619acbc-e763-453c-8364-dffdaaf19484`)
  - Founding Design Engineer (`https://jobs.ashbyhq.com/capy/114446f0-1545-45a3-94ee-acd6da9c4f74`)
- Related parent-company/infra assets (Scrapybara, Inc.)
  - Scrapybara marketing + blog + docs (`https://scrapybara.com/`, `https://scrapybara.com/blog`, `https://docs.scrapybara.com/llms.txt`)
  - OSS repos (shallow clones):
    - `Scrapybara/codecapy` @ `9e76ee1fa2d624022614e9f9868fe93dc574834d` (cloned to `/tmp/codecapy_repo`)
    - `Scrapybara/scrapybara-oss` @ `2ce1d62594bdef20f6ea47a1744df0a285fe0914` (cloned to `/tmp/scrapybara_oss_repo`)

## What they lead with (product angles)

- **“Ship software you can’t code”** as the top-level promise (`capy.ai`).
- **AI “software engineer” framing** (not “copilot”): “ships dozens of features in parallel” and works end-to-end (`capy.ai`).
- **End-to-end software development lifecycle scope**: autonomously **triages issues**, executes code in **isolated VMs**, and **pushes PRs to GitHub** (`capy.ai`).
- **“Multiplayer coding agent”** positioning (launch tweet), implying team collaboration workflows / multiple parallel threads (“jams”).
- **Repo-level instruction surface**: explicitly calls out support for **VM configuration**, **GitHub**, and **`AGENTS.md`** (`capy.ai`).

## Tech stack angles (how it’s built / how it runs)

### Execution model (implied)

- **Cloud-native agent runtime**: job posting calls it “the world’s first AI Software Engineer that lives natively in the cloud” (Ashby posting).
- **Parallelism as a core unit**: pricing is based on “concurrent jams” (5 → 25 → unlimited), suggesting parallel task/workspace execution per seat.
- **GitHub-first delivery**: PR creation/push is part of the core workflow (marketing).

### Concrete implementation signals

- **Capy web app**: Next.js on Vercel (`server: Vercel`, `x-powered-by: Next.js`), uses **Clerk** for auth (`clerk.capy.ai`) and **Sentry** traces in HTML.
- **Infra requirements from hiring**:
  - Backend: **TypeScript (Next.js)**.
  - Infra: **Terraform**, **Kubernetes**, **QEMU**, **AWS + GCP** (Founding Engineer posting).

### Related platform (Scrapybara) that likely underpins Capy

Capy’s legal entity is Scrapybara, Inc. and their public materials strongly suggest Capy builds on Scrapybara’s “virtual desktops for agents” platform:

- **Remote desktop instances** (Ubuntu + Windows) with browser, code execution, filesystem, and streaming (`docs.scrapybara.com/llms.txt`).
- **Unified “computer use” action space** + translation layer to normalize model idiosyncrasies (Scrapybara blog: “Unifying the Computer Use Action Space”).
- **Infra focus**: sub-second VM start times, multi-cluster/provider scaling, action-execution speedups (Scrapybara blog: “Speed, Scale, Stability”).
- **Model/provider integrations**: first-party support for OpenAI CUA + Responses API integration; Anthropic computer-use support (Scrapybara blog: “OpenAI CUA Starter Kit”, docs).
- **Benchmarks as a positioning lever**: “CapyBench” (private, 50 tasks, manually scored) and a model ranking table (Scrapybara blog: “OpenAI CUA Starter Kit”).
- **Open-source signals**:
  - `scrapybara-oss` exposes an `/v1/act` endpoint and a separate “computer” service (xdotool/VNC-style desktop control). The provider layer includes OpenAI **Responses API** types (computer tool calls) and an explicit “reasoning part” type.
  - `scrapybara-mcp` (repo README) ships an MCP server with tools like `start_instance`, `bash`, and `act` for virtual Ubuntu desktops.
  - `codecapy` shows their PR-bot architecture: generate UI tests with OpenAI models, execute them in Scrapybara instances via Claude computer-use, with repo-config via `capy.yaml`.

## Pricing / packaging (Capy)

- **Lite**: `$40/seat/mo` + `$40 monthly balance`, **5 concurrent jams**, **5 custom subdomains** (`capy.ai`).
- **Pro**: `$200/seat/mo` + `$200 monthly balance`, **25 concurrent jams**, **25 custom subdomains**, **priority access** (`capy.ai`).
- **Enterprise**: contact sales, **unlimited balance**, **unlimited jams**, **SOC-2**, **24/7 support** (`capy.ai`).

## Team / credibility

- **Legal entity**: Scrapybara, Inc. (Capy privacy/terms + site footer).
- **Backed by Y Combinator** (Capy site footer; Scrapybara site).
- **Hiring**: SF on-site roles with public comp bands (Ashby).
- **Named authors on Scrapybara blog** (potential team members / founders): Justin Sun, Nalin Semwal, Cooper Miller (`https://scrapybara.com/blog`).

## Open questions

- What exactly is a **“jam”** (lifecycle, resources, persistence) and how “multiplayer” works (multi-user collaboration vs multi-threaded agent work).
- What Capy’s **model routing** looks like (providers, default models) and whether users can bring keys.
- **Security boundaries**: what data is stored from repos/VMs; retention policy beyond generic privacy language; audit trails.
- Approval model for risky actions (PR creation, shell commands) and how it’s surfaced to users.
