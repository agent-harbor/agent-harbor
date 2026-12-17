# Private Artifacts in Cloud Setup

<!-- cspell:words dgst CENV CPAF devshell Devin Jules octet privite artificats opreations -->

**Status:** ☐ Planned. Partly implemented: the access fragment of the shipped `github-release`
implementation is rendered by `crates/ah-cloud-sessions/src/access.rs` (CENV-M3); the rest is not.
Three authoritative
requirements (CPAF-AREQ1 to CPAF-AREQ3); CPAF-D1 and CPAF-D2 are decided, CPAF-D3 is open. The design revisions of
2026-12-15 (the service set, the transport in Reprobuild, the signed `latest` pointer, one
workspace file) follow decisions CENV-D1 to CENV-D6 of [Cloud-Environments.md](Cloud-Environments.md),
approved by Zahary Karadjov (operator) on 2026-12-16. The evidence is the
research note
[2026-12-11-Cloud-Private-Artifact-Fetch.md](../docs/research/2026-12-11-Cloud-Private-Artifact-Fetch.md).

## Overview

The setup scripts of the LLM cloud services Agent Harbor drives (Claude Code cloud, Codex cloud,
Cursor and Grok Build cloud agents, the GitHub Copilot cloud agent, Antigravity remote agents)
prepare an environment before
the agent starts. Some of what they install is private: the Reprobuild dev-shell bundle, for
example, a Nix closure and shallow clones of a workspace project's repositories, which
`metacraft-labs/devshell-bundles` held publicly until 2026-12-10.

This spec defines four operations around a private artifact: **creating** it, **uploading** it,
**accessing** it from a setup script, and **provisioning** the setup scripts that access it. The
first three are orthogonal: a user's workspace chooses each one's implementation independently, and
Agent Harbor ships concrete implementations of each that a workspace can use as they are. The
first shipped route uploads to GitHub release assets and gives each service's setup script a
read-only GitHub App credential in the way that service handles best.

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
manifest's digests; a search of every committed file and repository, the setup logs and the
session transcript finds no credential (the service's setup configuration, where CPAF-AREQ2 lets
it live, is the only place one appears); revoking the service's token makes the next fetch fail
with a named error while every other service still fetches.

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

### CPAF-AREQ3: No manual step on rotation; a GitHub App where tokens can refresh automatically `[status:approved]`

_Source: operator, 2026-12-11, CPAF-D2._ ☐ Not implemented.

No credential rotation needs a manual step. Where a service can take credentials that are
refreshed automatically, the credential is a GitHub App's short-lived installation token, minted
and provisioned into the service by Agent Harbor without a person; where a service cannot, the
credential is long-lived, read-only and scoped to the artifact repository.

The operator's words: "I don't want to go through a manual process on each rotation. If this is not
possible, we should use long-lived credentials. Github apps are acceptable."

_Why:_ a rotation that needs a person every few weeks across six services does not happen
reliably.

_Observed by:_ over 30 days, the fleet refreshes every automatically refreshed credential with no
person involved, and every service still fetches; the credential of every service in the
long-lived tier reads the artifact repository and nothing else, which a request for another
repository, refused with 403 or 404, shows.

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

> **Decided 2026-12-11** (CPAF-AREQ3). The operator ruled out a manual step per rotation, accepted a
> GitHub App, and accepted long-lived credentials where nothing else works. The options were A (a
> dedicated machine account's fine-grained tokens with a 90-day expiry, recommended), B (the
> operator's account) and C (a GitHub App). The answer is C wherever tokens can be refreshed
> automatically, and a long-lived, repository-scoped credential elsewhere; A's 90-day manual
> rotation is not taken.

### CPAF-D3: One artifact-reader App, or one per service

> **Decision Needed:** CPAF-D3. _Proposed, awaiting the owner; recommendation: A._ Do all services
> share the one artifact-reader GitHub App, each with its own private keys, or does each service
> get an App of its own?
>
> - **A (Proposed; what the design below assumes):** one App, "artifact reader", installed on the
>   artifact repository alone, with a private key per service and environment.
> - **B:** one App per service, `artifact-reader-<service>`, each installed on the artifact
>   repository alone, with a private key per environment of that service.
>
> _Trade-off:_ GitHub logs no audit event per installation-token mint and cannot say which of an
> App's keys minted a token. The requests a token makes are attributed to its App only where they
> are logged at all: GitHub's audit log records API requests only when an enterprise has opted
> into API-request events, and then only for security-relevant endpoints, so a plain read of a
> release asset may leave no record under either option. Where they are logged, under A a
> request from an unexpected place is attributable to the App, not to a service, and the one
> immediate cut-off that needs no key lookup (suspending or uninstalling the App) stops every
> service at once; a single leaked key is still revoked alone by deleting it. Under B, every logged
> request names its service (under the same audit-log condition) and suspending one App stops one
> service; the cost is five Apps to create, install and keep identical (a permission or
> installation added to one but not the others is drift), a change to the approved workspace
> declaration of [Cloud-Environments.md](Cloud-Environments.md) (a family's `access` takes one
> `app-id` and one `installation-id`, and the per-service tables refuse unknown keys, so B needs
> per-service values there), and the 25-key limit per App bounding each
> service's environments rather than all of them together (A: at most 25 environments across every
> service and the provisioning host).
>
> _Reason for A:_ it is the design this spec already describes, and the one
> [Cloud-Environments.md](Cloud-Environments.md), approved with CENV-D1 to CENV-D7, was written
> against (those decisions do not themselves decide the number of Apps); the per-key revocation
> that matters for a leak works under both; and B can be adopted later by creating the per-service
> Apps, extending the declaration and provisioning again, without changing any operation. B is preferable if the
> fleet expects more than about 20 long-lived environments, or if per-service attribution in
> GitHub's log is required and the organization records API-request events.
>
> _Assumed by:_ [The read credential](#the-read-credential), [Threats](#threats).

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
- **access verifies before use.** Each part is checked against the manifest, and a mismatch fails
  setup and names the part. The setup text reads the family's `latest` manifest rather than pinning
  its digest, so a publish needs no rewrite of any environment's setup text (CENV-D3);
  the integrity anchor is the artifact host over `https://` until `latest.json` is signed
  (reprobuild-pm `spec/Workspace-Bundles.md` §11).
- **The transport is Reprobuild's.** create, upload and access of the dev-shell bundle are `repro
bundle create`, `repro bundle publish` and `restore.sh` / `repro bundle restore`; access passes the
  token to the restore through the environment or a file descriptor (CENV-D1; reprobuild
  change U1 of [Cloud-Environments.md](Cloud-Environments.md)). Agent Harbor's own code is the
  credential step and provision.
- **access never prints a credential or a signed URL.** A token travels to `curl` in a header read
  from an environment variable or standard input, never on a command line, and is never written to
  disk (no `.netrc`, no `git config`, no file in a snapshot).
- **provision is the only operation that touches a service.** It writes the setup script (the
  access fragment, plus the credential when the service has nowhere else to keep it) and, where
  the service has a secret store, the credential into that store.

### Declaring the operations in a workspace

Serves: CPAF-AREQ2.

A workspace declares its choice in `.agents/cloud-environments.toml` (CENV-D5), one `[family.<name>]` table per artifact family.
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

### The read credential

Serves: CPAF-AREQ1, CPAF-AREQ3. Assumes: CPAF-D3 A.

- **One GitHub App,** "artifact reader", with **Contents: read** (and the **Metadata: read** GitHub
  grants every app), installed on the artifact repository alone. It belongs to the organization,
  not to a person. GitHub allows at most 25 private keys per App (changelog 2024-11-08), which
  bounds the long-lived environments and the provisioning host together.
- **Every token request names its scope.** A token request that names neither repositories nor
  permissions gets everything the installation and the App have, so the tokens Agent Harbor mints
  would widen silently if the App later gained a permission or another installation. Every mint, in
  either tier, therefore asks for `repositories: [<artifact repository>]` and
  `permissions: {contents: read}` in the body of
  `POST /app/installations/{installation_id}/access_tokens`. That binds Agent Harbor's own mints,
  not a leaked key, which can mint an unscoped token with everything the App has; the bound on a
  key is the App's own permissions and installations, so adding either to the artifact-reader App
  is a reviewed change.
- **Two tiers.** A service is in the **refreshed** tier when Agent Harbor can replace its
  credential automatically at least every 30 minutes without rebuilding its cached environment, by
  the service's API or by any other automation that meets that; otherwise it is in the
  **long-lived** tier (on Claude Code and Codex, changing the setup script or a secret rebuilds the
  cached environment).
  - **Refreshed:** the fleet's provisioning step holds one of the App's private keys, mints a
    scoped installation token, and writes it into the service's secret every 30 minutes, before the
    one-hour token expires. No credential in the service outlives an hour. When provisioning for
    an environment stops (the environment is retired, or a leak is suspected), it revokes the last
    token at once with `DELETE /installation/token`, authenticated as that token. GitHub announced
    a stateless installation-token format from 2026-04-27 (`ghs_APPID_JWT`); whether such a token
    can still be revoked early is **unverified**, and until it is, the hour bounds a token that
    cannot.
  - **Long-lived:** the service holds a **private key of the App** dedicated to that service and
    environment, and its setup script mints its own scoped installation token (a JWT signed with
    the key, exchanged at GitHub's API) before the fetch. The key needs no rotation, is tied to no
    person, and is revoked alone by deleting it in the App's settings.
- **Signing without a key file.** The setup script signs the App's JWT with `openssl dgst -sha256
-sign <(printf '%s\n' "$KEY")`: bash's process substitution hands openssl a pipe under
  `/dev/fd`, so the key never reaches the disk or the snapshot. The script runs under bash, which
  every surveyed service's setup uses.
- **The fallback.** A fine-grained token of a machine account without expiry is the fallback where
  a setup script cannot sign a JWT. GitHub organizations cap fine-grained tokens at 366 days by
  default (enterprises may enforce a cap too), and a token that expires needs a manual renewal,
  which CPAF-AREQ3 rules out; so the fallback is available only where the organization's token
  policy allows no expiration, and a service that needs it otherwise has no compliant credential
  and is reported as such.

### Token delivery per service

Serves: CPAF-AREQ1, CPAF-AREQ2, CPAF-AREQ3.

| Service            | Tier                                                                                                                   | Where the credential lives                                                 | Readable by the agent                                                                |
| ------------------ | ---------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------- | ------------------------------------------------------------------------------------ |
| Claude Code cloud  | Long-lived                                                                                                             | An App private key **embedded in the setup script**                        | Not in the VM after setup; readable by every user of the environment in its settings |
| Codex cloud        | Long-lived                                                                                                             | An App private key in a Codex **Secret**                                   | No: removed before the agent phase                                                   |
| Copilot            | Refreshed, where GitHub's API writes Agents secrets                                                                    | An installation token in an **Agents** secret                              | Yes; masked in session logs                                                          |
| Cursor, Grok Build | Refreshed if Cursor's API writes secrets, else long-lived                                                              | A dashboard secret                                                         | Yes                                                                                  |
| Antigravity        | Refreshed if `agy` `/credentials` rewrites it (setup runs every conversation, so no cache is rebuilt), else long-lived | An environment variable of the project (a network secret if setup sees it) | Variables yes; network secrets never enter the VM                                    |

- **Claude Code.** A setup script has no secret mechanism: it runs before the environment's
  variables are set, and network secrets are never attached to setup-script requests or to
  GitHub. The key is therefore part of the setup text, held in a shell variable for the mint and
  unset afterwards. All GitHub traffic from the session passes Anthropic's GitHub proxy, which
  serves the API only for repositories attached to the session; whether it also passes a caller's
  own token for an unattached repository during setup is **unverified**, and so is whether it
  passes the token mint itself (`POST /app/installations/{id}/access_tokens` with the App's JWT)
  unaltered; Anthropic's documentation (read 2026-12-15) says the proxy answers 403 for any
  repository not attached to the session, and that network secrets are never attached to
  setup-script requests. The shipped implementation therefore attaches the artifact repository to
  the environment as well. Before the implementation is accepted, a live check in a fresh
  environment measures whether the mint passes the proxy, which of the two (the minted token or
  the attachment) the setup phase needs, and whether GitHub's asset host is on the environment's
  allowlist. If the proxy refuses or rewrites the mint, Claude Code relies on the attachment
  alone, which needs no credential in the VM; if the setup phase cannot read a release through the
  proxy at all, the private R2 bucket with a read-only token of CENV-D2 is Claude Code's access
  implementation instead.
- **The refreshed tier needs automation** that replaces the service's secret every 30 minutes
  without rebuilding its environment; each cell that assumes an API for it is confirmed when its
  implementation lands, and a service with no such route moves to the long-lived tier.
- **Every service and environment has its own credential,** revocable alone.

On every service the credential (an App private key, or an installation token the fleet minted)
lives only in the cloud environment's own setup configuration: the service's settings for that
environment (Claude Code's **Setup script** field, or the secret store the table names), written
there by provision through the service's API or by browser automation. provision reads the App's
private keys from the operator's credential store and writes each nowhere else, so no key and no
token is ever in a committed file (`.cursor/environment.json` and `copilot-setup-steps.yml` name
the secret, never its value), a repository, a log or a chat. A setup script never echoes either:
tracing is switched off (`set +x`) around every line that sets or uses the key or a token minted
from it, so a script run under `set -x` does not print them.

### Provisioning per service

Serves: CPAF-AREQ2, CPAF-AREQ3.

provision uses a service's API where one covers the setup script and the secret, and browser
automation where none does:

| Service           | Setup script                                                         | Credential                                             | Means                                                                                                    |
| ----------------- | -------------------------------------------------------------------- | ------------------------------------------------------ | -------------------------------------------------------------------------------------------------------- |
| Claude Code cloud | the environment's **Setup script** field                             | embedded in it                                         | browser automation through the operator's browser profile (CLD-AREQ22); no environment API is documented |
| Codex cloud       | the environment's setup script                                       | the environment's Secrets                              | browser automation ([Browser-Automation/Codex.md](Browser-Automation/Codex.md)) until an API is found    |
| Cursor            | `.cursor/environment.json` committed to the repository               | the dashboard's secrets                                | a commit, and browser automation for the secret unless Cursor's API covers it                            |
| Copilot           | `.github/workflows/copilot-setup-steps.yml` committed                | an Agents secret                                       | a commit, and GitHub's REST API for the secret where it covers the Agents type                           |
| Antigravity       | `.agents/environment.json` committed, and the project's setup script | the project's environment variables or network secrets | a commit, and `agy --remote-agent` `/projects` and `/credentials` in a pty                               |

Each cell that names an API is to be confirmed when its implementation lands; until then the
browser route is the one that works. The refreshed tier's 30-minute refresh is provision run on a
schedule by the fleet, through the API; the long-lived tier is provisioned once per environment,
and again only when a key is revoked or the environment is recreated (CPAF-AREQ3).

### Threats

Serves: CPAF-AREQ1, CPAF-AREQ3.

| Threat                                                            | Refreshed tier (installation token)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | Long-lived tier (App private key)                                                                                                                                                                                                                                                                                                                                                                |
| ----------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Every user of a Claude Code environment can read its setup script | —                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | They can read the key and mint read tokens for the artifact repository until it is revoked; each shared environment has its own key; who may read the bundle is D-X-5                                                                                                                                                                                                                            |
| A prompt-injected agent reads the credential and sends it out     | It works for at most one hour, on one repository, read-only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | It works until revoked, on one repository, read-only                                                                                                                                                                                                                                                                                                                                             |
| The credential appears in setup output, a log or the snapshot     | access never prints it, never writes it to disk, and unsets it after use; a test greps the logs and the snapshot                                                                                                                                                                                                                                                                                                                                                                                                                                  | Same                                                                                                                                                                                                                                                                                                                                                                                             |
| Scope                                                             | One repository, Contents: read, named in every token request                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | Tokens the setup script mints are the same, since it names the repository and the permission in every request. The key itself is bounded only by the App: whoever holds a leaked key can mint an unscoped token with everything the App has, so the bound is the App's own permissions and installations, kept to Contents: read on the artifact repository by reviewing every change to the App |
| Rotation                                                          | Every 30 minutes, by the fleet, through the API; no person                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | None needed (CPAF-AREQ3); a key is replaced only when revoked                                                                                                                                                                                                                                                                                                                                    |
| Revocation                                                        | Stop provisioning and revoke the last token with `DELETE /installation/token` (a stateless token: unverified, else within the hour)                                                                                                                                                                                                                                                                                                                                                                                                               | Delete that environment's key in the App's settings; the next mint fails; no other service is affected; nothing is republished. Suspending the App stops every service at once (CPAF-D3)                                                                                                                                                                                                         |
| A leak goes unnoticed                                             | Bounded by the hour                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | GitHub logs no event per mint and cannot attribute a mint to a key. A token's requests are recorded only where the enterprise has opted into API-request audit events, and only for security-relevant endpoints; where they are, they name the App, not a service or an environment (CPAF-D3 B would name the service). An alert on such access is a later addition                              |
| The fleet's provisioning host is compromised                      | It holds the refreshed tier's App key (scoped mints of the artifact repository) and the credentials that write each service's secrets and setup scripts: the `gh` login with the `repo` and `workflow` scopes that Copilot's apply needs, the Codex login, Cursor's API key, the Antigravity credentials, and the browser profiles provision drives. With those an attacker can replace a setup script or a secret, which runs with the setup phase's privileges (root on most services; the agent user on Codex) in every environment it reaches | The same write credentials reach the long-lived environments' setup scripts. The host is therefore to carry the MS-1 milestones (`metacraft-dev-guidelines` `policies/deployment-security-architecture.md`) and to hold each write credential at the narrowest scope its service offers; neither is in place today, and the `gh` scopes above are broader than reading the artifact repository   |
| A substituted or truncated artifact                               | The per-part digests in the manifest; the manifest itself is the family's `latest` pointer (CENV-D3), anchored by its signature (U5 of Cloud-Environments.md). Until U5 lands, the artifact host over `https://` is the only anchor, so a writer of the artifact repository can substitute the manifest and its parts together; CENV-D3 therefore makes U5 a prerequisite of CENV-M2                                                                                                                                                              | Same                                                                                                                                                                                                                                                                                                                                                                                             |
| The setup script fetched from the store is replaced               | The setup text carries the access fragment itself. With the `latest` pointer (CENV-D3) it runs the `restore.sh` the artifact host serves, so a writer of the artifact repository could run code in setup; `latest.json` and `restore.sh` are therefore signed and verified before anything runs (U5 of Cloud-Environments.md, a prerequisite of CENV-M2)                                                                                                                                                                                          | Same                                                                                                                                                                                                                                                                                                                                                                                             |

What the long-lived tier gives up against the gateway design (CPAF-D1's option A): on Claude Code
a gateway key would have been a network secret, which cannot be read back after it is saved and
never enters the VM, whereas the embedded key is readable by every user of the environment; on
Cursor and Copilot the gateway would have taken their OIDC tokens and held no stored secret at
all; and the gateway would have logged every issue per caller and enforced one central policy.
On Codex nothing is lost in this respect: neither design lets the agent read the credential. A
leaked gateway URL would also have expired in minutes. The operator accepted long-lived
credentials where automatic refresh is not possible.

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
