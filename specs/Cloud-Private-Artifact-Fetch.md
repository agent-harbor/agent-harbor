# Private Artifacts in Cloud Setup

<!-- cspell:words CPAF devshell Devin Jules octet privite artificats opreations -->

**Status:** ☐ Planned. Specification only; nothing here is implemented. Two authoritative
requirements (CPAF-AREQ1, CPAF-AREQ2); CPAF-D1 is decided, CPAF-D2 is open. The evidence is the
research note
[2026-12-11-Cloud-Private-Artifact-Fetch.md](../docs/research/2026-12-11-Cloud-Private-Artifact-Fetch.md).

## Overview

The setup scripts of the LLM cloud services Agent Harbor drives (Claude Code cloud, Codex cloud,
Cursor cloud agents, the GitHub Copilot cloud agent, Jules, Devin) prepare an environment before
the agent starts. Some of what they install is private: the Reprobuild dev-shell bundle, for
example, a Nix closure and shallow clones of a workspace project's repositories, which
`metacraft-labs/devshell-bundles` held publicly until 2026-12-10.

This spec defines four operations around a private artifact: **creating** it, **uploading** it,
**accessing** it from a setup script, and **provisioning** the setup scripts that access it. The
first three are orthogonal: a user's workspace chooses each one's implementation independently, and
Agent Harbor ships concrete implementations of each that a workspace can use as they are. The
first shipped route uploads to GitHub release assets and gives each service's setup script a
read-only token in the way that service handles best.

Which private trees a bundle may contain, and so which sessions may receive them, is a separate
decision (the campaign's D-X-5).

## Authoritative Requirements

### CPAF-AREQ1: Every LLM cloud service's setup can fetch private artifacts `[status:approved]`

_Source: operator, 2026-12-11, D-X-4._ ☐ Not implemented.

The setup step of every LLM cloud service Agent Harbor uses can fetch private artifacts, the full
Reprobuild dev-shell bundle among them, securely: no credential is committed or written to a log
or a chat transcript, every credential can be revoked without republishing the artifacts, and
each credential reads only the artifacts it is for. A setup script may embed its credential
(CPAF-AREQ2).

The operator's words: "We need to figure out a way to fetch private binaries from the setup scripts
on all LLM cloud services".

_Why:_ the bundle is what makes a Reprobuild session possible in a cloud environment (a 17.2 GiB
shell with 128 `github:` flake nodes), and it went private because it carries private source.

_Observed by:_ on each service in [Token delivery per service](#token-delivery-per-service), a
fresh environment's setup restores the current private bundle and verifies every part against the
manifest's digests; a search of the setup logs, the session transcript and the repositories finds
no credential; revoking the service's token makes the next fetch fail with a named error while
every other service still fetches.

The constraints are the operator's brief, restated, as CPAF-AREQ2 relaxed them: the brief also
kept tokens out of files, and the operator then accepted tokens embedded in setup scripts.

### CPAF-AREQ2: Orthogonal operations, workspace-defined, with shipped implementations `[status:approved]`

_Source: operator, 2026-12-11, CPAF-D1._ ☐ Not implemented.

Creating a private artifact, uploading it, and accessing it from a setup script are orthogonal
operations. Agent Harbor defines each abstractly, a user's workspace defines each concretely, and
Agent Harbor ships a few concrete implementations that a workspace can use as they are; the first
uploads to GitHub release assets and gives each setup script a token in the way most appropriate
for its service. Secrets may be embedded in setup scripts. Agent Harbor creates and manages the
setup scripts through each service's own means, and through browser automation where a service
provides none.

The operator's words: "We can live with secrets being embedded in the setup scripts. The shape I'm
going to use is privite binaries being uploaded to Github as release artificats, accessed through
some appropriate token provided to the setup script in the most appropriate way for the given
service. Please note that the creation of these artifacts, where they are uploaded and how they are
accessed in the setup scripts are orthogonal concerns. Agent Harbor can describe the required
opreations in abstract way, allowing the users' workspace to define each step concretely. Agent
Harbor can also ship few concrete implementations of the abstractly defined operations, so users
who are happy with the options we have developed can use them right away, but the system remains
adaptable to the user's need. The creation and management of the setup scripts can be done in a
similar way to how we did it during the current cloud campaign (i.e. with browser automation) when
no other means are provided."

_Why:_ users differ in what they build, where they host it and how their services take secrets;
fixed choices would fit only Metacraft's.

_Observed by:_ a workspace that declares the shipped implementations restores the dev-shell bundle
on every service with no code of its own; a workspace that replaces one operation (an S3 upload
instead of GitHub release assets, say) and keeps the other two works the same way; Agent Harbor
writes each service's setup script and token through its API where one exists, and through the
browser automation of [Claude-Code-Web.md](3rd-Party-Agents/Claude-Code-Web.md) CLD-AREQ22 where
none does.

## Decisions

### CPAF-D1: How setup steps authenticate

> **Decided 2026-12-11** (CPAF-AREQ2). The operator chose GitHub release assets read with a token
> delivered to the setup script in the most appropriate way per service, embedded secrets
> accepted, behind orthogonal operations a workspace defines. The options were A (an artifact
> gateway issuing pre-signed URLs, recommended), B (per-service read-only GitHub tokens) and C (OIDC
> federation for Cursor and Copilot, B for the rest). The answer is closest to B. The gateway of A
> remains possible as another implementation of the access operation
> ([Later implementations](#later-implementations)).

### CPAF-D2: Who owns the read token

> **Decision Needed:** CPAF-D2. _Proposed, awaiting the owner; recommendation: A._ Whose GitHub
> identity issues the read-only tokens the setup scripts embed?
>
> - **A (Proposed):** a dedicated machine account, a member of the organization with read access
>   to the artifact repository alone, issuing one fine-grained token per service and environment
>   (**Contents: read** on that repository, 90-day expiry).
> - **B:** the operator's own account, with the same per-token scope and expiry.
> - **C:** a GitHub App installed on the artifact repository alone, whose installation tokens
>   last one hour; a setup script then embeds a credential for a small minting endpoint instead of
>   a GitHub token, which is the gateway of CPAF-D1 A in all but name.
>
> _Reason for A:_ a leaked token then reads one repository and is tied to no person, and removing
> the account or its access revokes every token at once; B ties every environment to one person's
> account, whose broader access a token mis-scoped at creation would expose; C needs a deployed
> service.
>
> _Assumed by:_ [Token delivery per service](#token-delivery-per-service),
> [Provisioning per service](#provisioning-per-service) and [Threats](#threats).

## Design

### The four operations

Serves: CPAF-AREQ2.

| Operation     | Input                                                       | Output                                                            | Runs where                    |
| ------------- | ----------------------------------------------------------- | ----------------------------------------------------------------- | ----------------------------- |
| **create**    | what to build (a project, a system)                         | an artifact set: parts on disk and a manifest                     | a workstation or a CI runner  |
| **upload**    | an artifact set                                             | locators for its parts and its manifest, recorded in the manifest | the same                      |
| **access**    | a manifest locator and a credential                         | the verified parts on the setup host's disk                       | the cloud environment's setup |
| **provision** | a service, an environment, an access fragment, a credential | the environment's setup script and secret, written                | the operator's host           |

- **The manifest is the contract** between the operations: the artifact set's name and id, its
  creation time, and for each part its name, size, SHA-256 and locator. create writes it without
  locators, upload adds them, access reads it. Its format is the one the dev-shell bundles already
  use (`latest.json`, content-addressed halves, 64 MiB parts).
- **access verifies before use.** The setup text pins the manifest's digest; each part is checked
  against the manifest. A mismatch fails setup and names the part.
- **access never prints a credential or a signed URL.** A token travels to `curl` in a header read
  from an environment variable or standard input, never on a command line, and is never written to
  disk (no `.netrc`, no `git config`, no file in a snapshot).
- **provision is the only operation that touches a service.** It writes the setup script (the
  access fragment, plus the token when the service has nowhere else to keep it) and, where the
  service has a secret store, the token into that store.

### Declaring the operations in a workspace

Serves: CPAF-AREQ2.

A workspace declares its choice in `.agents/cloud-artifacts.toml`, one table per artifact family.
Each operation names either a shipped implementation or a command of the workspace's own, which
receives its inputs as JSON on standard input and writes its outputs as JSON on standard output:

```toml
[family.devshell-reprobuild]
create = { shipped = "devshell-bundle", project = "reprobuild", system = "x86_64-linux" }
upload = { shipped = "github-release", repository = "metacraft-labs/devshell-bundles" }
access = { shipped = "github-release" }

[family.my-tools]
create = { command = ["./scripts/build-tools.sh"] }
upload = { command = ["./scripts/upload-to-s3.sh"] }
access = { command = ["./scripts/s3-fetch-fragment.sh"] }   # prints the setup fragment
```

The file names no credential. Credentials come from the operator's credential store when
provision runs, and reach only the service.

### Shipped implementations

Serves: CPAF-AREQ2.

| Operation | Implementation    | What it does                                                                                                                                                                |
| --------- | ----------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| create    | `devshell-bundle` | builds a workspace project's dev shells and packs the closure and the sources (`metacraft-labs/infra` `scripts/devshell-bundles/build-bundle.sh`, or `repro bundle create`) |
| upload    | `github-release`  | one release per artifact id in the named repository, its parts and manifest as assets, and a `latest-<family>` release whose asset is the current manifest                  |
| access    | `github-release`  | reads the `latest-<family>` manifest asset, then each part, through `GET /repos/{owner}/{repo}/releases/assets/{id}` with `Accept: application/octet-stream` and the token  |
| provision | per service       | see [Provisioning per service](#provisioning-per-service)                                                                                                                   |

The GitHub release API answers an asset request with a redirect to a short-lived signed download
URL on GitHub's asset host; access follows it without forwarding the token to that host. Releases
are created by the upload operation on a workstation or a CI runner, never from a Claude Code
session, which may not create releases.

### Token delivery per service

Serves: CPAF-AREQ1, CPAF-AREQ2. Assumes: CPAF-D2 A.

The most appropriate place for the token on each service, from the research note's survey:

| Service           | Where the token lives                                      | Readable by the agent                                                                | Note                                                                           |
| ----------------- | ---------------------------------------------------------- | ------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------ |
| Claude Code cloud | **Embedded in the setup script**                           | Not in the VM after setup; readable by every user of the environment in its settings | The setup script sees no environment variable and no network secret; see below |
| Codex cloud       | A Codex **Secret**                                         | No: removed before the agent phase                                                   |                                                                                |
| Cursor            | A dashboard secret read by the `install` command           | Yes                                                                                  |                                                                                |
| Copilot           | An **Agents** secret read by `copilot-setup-steps.yml`     | Yes; masked in session logs                                                          |                                                                                |
| Jules             | A repository environment variable (a secret where offered) | When the task enables it                                                             | Jules' secret type is unverified                                               |
| Devin             | A secret                                                   | Yes                                                                                  | Never written into a file during the build, or it lands in the snapshot        |

- **Claude Code.** A setup script has no secret mechanism: it runs before the environment's
  variables are set, and network secrets are never attached to setup-script requests or to
  GitHub. The token is therefore part of the setup text, held in a shell variable for the fetch
  and unset afterwards. All GitHub traffic from the session passes Anthropic's GitHub proxy, which
  serves the API only for repositories attached to the session; whether it also passes a caller's
  own token for an unattached repository during setup is **unverified**. The shipped
  implementation therefore attaches the artifact repository to the environment as well. Before
  the implementation is accepted, a live check in a fresh environment measures which of the two
  the setup phase needs, and whether GitHub's asset host is on the environment's allowlist.
- **Cursor, Copilot, Jules, Devin** leave the token readable by the agent, so each service and
  environment has its own token, revocable alone.

On every service the token lives only in the cloud environment's own setup configuration: the
service's settings for that environment (Claude Code's **Setup script** field, or the secret store
the table names), written there by provision through the service's API or by browser automation.
provision reads it from the operator's credential store and writes it nowhere else, so the token is
never in a committed file (`.cursor/environment.json` and `copilot-setup-steps.yml` name the
secret, never its value), a repository, a log or a chat. A setup script never echoes it: tracing is
switched off (`set +x`) around every line that sets or uses the token, so a script run under
`set -x` does not print it.

### Provisioning per service

Serves: CPAF-AREQ2. Assumes: CPAF-D2 A.

provision uses a service's API where one covers the setup script and the secret, and browser
automation where none does:

| Service           | Setup script                                           | Token                                  | Means                                                                                                    |
| ----------------- | ------------------------------------------------------ | -------------------------------------- | -------------------------------------------------------------------------------------------------------- |
| Claude Code cloud | the environment's **Setup script** field               | embedded in it                         | browser automation through the operator's browser profile (CLD-AREQ22); no environment API is documented |
| Codex cloud       | the environment's setup script                         | the environment's Secrets              | browser automation ([Browser-Automation/Codex.md](Browser-Automation/Codex.md)) until an API is found    |
| Cursor            | `.cursor/environment.json` committed to the repository | the dashboard's secrets                | a commit, and browser automation for the secret unless Cursor's API covers it                            |
| Copilot           | `.github/workflows/copilot-setup-steps.yml` committed  | an Agents secret                       | a commit, and GitHub's REST API for the secret where it covers the Agents type                           |
| Jules             | the repository's setup script                          | the repository's environment variables | browser automation                                                                                       |
| Devin             | the blueprint                                          | the secrets tab                        | Devin's API where it covers them, otherwise browser automation                                           |

Each cell that names an API is to be confirmed when its implementation lands; until then the
browser route is the one that works. Rotating a token (see [Threats](#threats)) is provision
run again with the new token, so a 90-day rotation is one command per environment.

### Threats

Serves: CPAF-AREQ1. Assumes: CPAF-D2 A.

Embedding a token in a setup script trades exposure for simplicity. What that exposes, and what
bounds it:

| Threat                                                                                                               | Bound                                                                                                                                                              |
| -------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Every user of a Claude Code environment can read its setup script, token included                                    | The token reads one repository, read-only; shared environments get their own token; the environment's audience is part of deciding who may read the bundle (D-X-5) |
| A prompt-injected agent reads the token (Cursor, Copilot, Jules, Devin) and sends it out within the egress allowlist | Same scope; per-service tokens, so one revocation stops one service; the artifact repository holds release assets only, no source history                          |
| The token appears in setup output, a log or the snapshot                                                             | access never prints it, never writes it to disk, unsets it after the fetch; a test greps the logs and the snapshot for the token                                   |
| A token leaks and is not noticed                                                                                     | 90-day expiry; rotation through provision; GitHub's audit log for the machine account shows every download                                                         |
| Revocation                                                                                                           | Revoking one token (or the machine account's access) stops the next fetch everywhere it was used; nothing is republished                                           |
| A substituted or truncated artifact                                                                                  | The pinned manifest digest and per-part digests                                                                                                                    |
| The setup script fetched from the store is replaced                                                                  | access fetches no code: the setup text carries the access fragment itself, and anything it runs from the artifact set is verified first                            |

What embedding gives up against the gateway design: on Codex and Claude Code the agent would never
have seen a gateway key, Cursor and Copilot would have needed no stored secret (though on Cursor
the agent could have minted a token, which the gateway's policy would have bounded), and a leaked
URL would have expired in minutes. The operator accepted that trade.

### Later implementations

Serves: CPAF-AREQ2.

The operations admit more implementations without changing the other two:

- **upload:** R2 or S3 behind a private bucket.
- **access:** an artifact gateway that issues five-minute pre-signed URLs, authenticating Cursor
  and Copilot by their OIDC tokens (research note §4.2); it needs the MS-1 security milestones of
  `metacraft-dev-guidelines` `policies/deployment-security-architecture.md` before it holds a
  private bucket.

## Related documents

- [Claude-Code-Cloud-Setup.md](../docs/Claude-Code-Cloud-Setup.md): the Claude Code setup script and
  SessionStart hook.
- [Cloud-Setup-Mixins.md](Cloud-Setup-Mixins.md): the setup components the fetch sits beside.
- [3rd-Party-Agents/Claude-Code-Web.md](3rd-Party-Agents/Claude-Code-Web.md): CLD-AREQ22, the browser
  route that writes Claude Code environments.
- [3rd-Party-Agents/Cloud-Coding-Agents-Summary.md](3rd-Party-Agents/Cloud-Coding-Agents-Summary.md):
  the services.
