# Private Artifacts in Cloud Setup

<!-- cspell:words CPAF devshell devshells Devin Jules JWKS presigned -->

**Status:** ☐ Planned. Specification only; nothing here is implemented. One authoritative
requirement (CPAF-AREQ1) and one open decision (CPAF-D1). The evidence is the research note
[2026-12-11-Cloud-Private-Artifact-Fetch.md](../docs/research/2026-12-11-Cloud-Private-Artifact-Fetch.md).

## Overview

The setup scripts of the LLM cloud services Agent Harbor drives (Claude Code cloud, Codex cloud,
Cursor cloud agents, the GitHub Copilot cloud agent, Jules, Devin) prepare an environment before
the agent starts. Some of what they install is private: the Reprobuild dev-shell bundle, for
example, a Nix closure and shallow clones of a workspace project's repositories, which
`metacraft-labs/devshell-bundles` held publicly until 2026-12-10. This spec says how a setup step
fetches such an artifact on each service without committing, logging or exposing a credential.

It covers the fetch only. Which private trees a bundle may contain, and so which sessions may
receive them, is a separate decision (the campaign's D-X-5).

## Authoritative Requirements

### CPAF-AREQ1: Every LLM cloud service's setup can fetch private artifacts `[status:approved]`

_Source: operator, 2026-12-11, D-X-4._ ☐ Not implemented.

The setup step of every LLM cloud service Agent Harbor uses can fetch private artifacts, the full
Reprobuild dev-shell bundle among them, securely: no credential is committed, no token appears in
a file, a log or a chat transcript, every credential can be revoked without republishing the
artifacts, and each credential reads only the artifacts it is for.

The operator's words: "We need to figure out a way to fetch private binaries from the setup scripts
on all LLM cloud services".

_Why:_ the bundle is what makes a Reprobuild session possible in a cloud environment (a 17.2 GiB
shell with 128 `github:` flake nodes), and it went private because it carries private source.

_Observed by:_ on each service in [Per-service design](#per-service-design), a fresh environment's
setup step (or, on Claude Code, its first session start) restores the current private bundle and
verifies every part against the manifest's digests; a search of the environment's setup logs, the
session transcript, the setup text, the environment's variables and the restored filesystem finds
no credential; revoking the service's credential makes the next fetch fail with a named error
while every other service still fetches.

The security constraints in the requirement are the operator's brief, restated: credentials never
committed, never in files, logs or chat, revocable, least privilege.

## Decisions Needed

### CPAF-D1: How setup steps authenticate

> **Decision Needed:** CPAF-D1. _Proposed, awaiting the owner; recommendation: A._ Which mechanism
> gives each service's setup step access to private artifacts?
>
> - **A (Proposed):** an artifact gateway on the fleet's public hub that answers an authenticated
>   request with a pre-signed URL valid for minutes and for one object, from a private bucket.
>   Cursor and Copilot authenticate with their OIDC tokens (no stored secret); Codex with a gateway
>   key held as a Codex Secret (removed before the agent phase); Claude Code with a gateway key held
>   as a network secret (attached by Anthropic's proxy, never in the VM); Jules and Devin with a
>   gateway key as a secret variable. Until the gateway passes its security milestones, option B
>   serves as the stopgap.
> - **B:** one GitHub credential per service with **Contents: read** on the artifact repository
>   alone, held in each service's secret store; Claude Code fetches through its GitHub proxy with
>   the repository attached.
> - **C:** OIDC federation straight into the object store for Cursor and Copilot, and B for the
>   rest.
>
> _Reason for A:_ it is the only option under which the agent cannot read the credential on four
> of the six services, two services hold no secret at all, revocation is one row, and every issue
> of a URL is logged. B is available today but leaves a long-lived bearer token readable by the
> agent on four services.
>
> _Assumed by:_ [Per-service design](#per-service-design) and [The gateway](#the-gateway-proposed).
>
> _Under the other options:_ B removes the gateway and its MS-1 milestones and keeps the GitHub
> repository as the store; C keeps the gateway only for the services without OIDC.

## Design

### What every fetch does

Serves: CPAF-AREQ1.

1. **Verify before use.** A fetch knows the digest of what it fetches before it fetches it: the
   manifest's digest is pinned in the setup text, and each part's SHA-256 is in the manifest. A
   part that does not match is refused and the setup step fails with its name.
2. **Credentials stay out of files and output.** A credential is read from the service's secret
   mechanism into the fetching process's environment only, passed to `curl` through a header read
   from standard input or an environment variable (never on its command line), and never written to
   disk: no `.netrc`, no `git config`, no file in the snapshot. Setup output prints artifact names
   and digests, never URLs that carry a signature or a token.
3. **The setup script itself is verified.** A setup script fetched from the store (as
   `claude-env-setup.sh` is today) is checked against a digest pinned in the environment's setup
   text, so whoever can write the store cannot run code as root in every environment.

### Per-service design

Serves: CPAF-AREQ1. Assumes: CPAF-D1 A.

| Service           | When the fetch runs                | Credential                                                                  | Readable by the agent |
| ----------------- | ---------------------------------- | --------------------------------------------------------------------------- | --------------------- |
| Claude Code cloud | The SessionStart hook, once per VM | Gateway key as a network secret bound to the gateway's host                 | No                    |
| Codex cloud       | The setup script                   | Gateway key as a Codex Secret                                               | No                    |
| Cursor            | The `install` command              | OIDC token minted from `/run/cursor/api.sock` with `aud` set to the gateway | Not stored            |
| Copilot           | `copilot-setup-steps.yml`          | GitHub Actions OIDC token (`permissions: id-token: write`)                  | Not stored            |
| Jules             | The setup script                   | Gateway key as a secret variable                                            | Yes                   |
| Devin             | The blueprint's build              | Gateway key as a secret                                                     | Yes                   |

- **Claude Code cannot fetch in the setup script.** The setup script runs before the environment's
  variables are set, and Anthropic's agent proxy never attaches a network secret to a setup-script
  request, so the private part of an environment arrives after setup, from the SessionStart hook
  (`claude-code-session-start`), once per VM under the existing marker. It is therefore not in the
  cached snapshot, and each new VM downloads it. The hook starts the download in the background
  when it would exceed the hook's time budget.
- **Codex** fetches during setup, and its container cache keeps the result for up to 12 hours.
- **Cursor** and **Copilot** need no stored secret. Cursor's token socket is also reachable by the
  agent, so the gateway's policy, not the token's presence, limits what a token can fetch.
- **Jules** and **Devin** leave the key readable by the agent; each has its own key, so one can be
  revoked without touching the others.

### The gateway (proposed)

Serves: CPAF-AREQ1. Assumes: CPAF-D1 A.

- **Endpoint.** `POST /v1/artifacts/<family>/<object>` on the fleet's public hub, answering `303`
  to a pre-signed URL for that one object, valid for 5 minutes. The bucket has no public hostname.
- **Authentication.** An OIDC token is verified against its issuer's JWKS, with `iss`, `aud` (the
  gateway's own URL, rejected otherwise, since Cursor mints any audience asked for), `exp` and
  `nbf` checked; it is then authorized on its claims: Cursor's `team_id` and `repo_urls` (with
  `repo_count`), GitHub's `repository`, `environment` and `job_workflow_ref`. A gateway key is a
  random bearer string, one per service and environment, stored hashed.
- **Policy.** A table maps each authenticated caller to the artifact families it may read; a key or
  a claim set not in the table gets `403`.
- **Audit.** Each issue records the caller, the family and object, and the time; never the
  pre-signed URL.
- **Revocation.** Deleting a key's row, or a claim set's, takes effect on the next request; the URLs
  already issued expire within 5 minutes.
- **Before it holds a private bucket,** it carries the MS-1 milestone set of
  `metacraft-dev-guidelines` `policies/deployment-security-architecture.md` (threat model,
  confinement, isolation, detection, adversarial audit, drill), and it is deployed only after the
  infrastructure hold of 2026-12 lifts.

### The route that works today

Serves: CPAF-AREQ1 (partially).

On Claude Code, attaching `metacraft-labs/devshell-bundles` to the environment's repositories lets
a running session download the bundle through the GitHub proxy, with no token in the VM (measured
2026-12-10 in reprobuild-pm `Measurements/2026-12-10-Reprobuild-Bundle-Cloud-Probe.md`: the contents
API answered 200 and the restore took about a minute). Whether the proxy also serves the setup
phase is unproven, so the restore runs from the SessionStart hook or as the session's first step.
The R2 route with a random URL prefix is not secure under CPAF-AREQ1: the prefix is a permanent
capability readable by everyone who can read the setup script.

## Related documents

- [Claude-Code-Cloud-Setup.md](../docs/Claude-Code-Cloud-Setup.md): the Claude Code setup script and
  SessionStart hook that run the fetch.
- [Cloud-Setup-Mixins.md](Cloud-Setup-Mixins.md): the setup components the fetch sits beside.
- [3rd-Party-Agents/Cloud-Coding-Agents-Summary.md](3rd-Party-Agents/Cloud-Coding-Agents-Summary.md):
  the services.
