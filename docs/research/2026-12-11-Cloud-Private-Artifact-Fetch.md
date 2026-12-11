# Fetching private artifacts from LLM cloud environments

<!-- cspell:words CPAF devshell devshells Devin Jules JWKS Grok CODEOWNERS rulesets -->

**Status:** research, 2026-12-11. Evidence for
[Cloud-Private-Artifact-Fetch.md](../../specs/Cloud-Private-Artifact-Fetch.md);
where the two disagree, the spec wins. Nothing here is implemented.

**Question (operator, 2026-12-11, D-X-4, verbatim):** "We need to figure out a way to fetch private
binaries from the setup scripts on all LLM cloud services".

The motivating case is the Reprobuild dev-shell bundle: a Nix closure plus shallow clones of every
repository of a workspace project, published as content-addressed 64 MiB parts. It reached Claude
Code cloud environments from a public location until 2026-12-10, when
`metacraft-labs/devshell-bundles` was made private because the bundle carried private source trees;
since then no environment can restore it from its setup script.

## 1. What exists today

Two publishing routes, both in `metacraft-labs/infra` `scripts/devshell-bundles/` (read at its
default branch on 2026-12-11):

- **R2 behind a capability URL.** `upload-bundle.sh` publishes to the `metacraft-devshells` R2 bucket,
  served at the public hostname `devshells.metacraft-labs.com` under a random URL prefix. The README
  states the consequence: "the random prefix is the only secret, because a setup script cannot read
  the environment's secrets. Anyone holding the printed setup script can download the bundle,
  including the private repos' source code in it." Rotation is a re-seal and a republish.
- **The private GitHub repository through Claude Code's GitHub proxy.** `upload-github.sh` writes
  the parts to orphan branches of `metacraft-labs/devshell-bundles`; the environment lists that
  repository under **Repositories**, and a script in the session downloads the parts through the
  contents API, which the session's GitHub proxy authenticates for attached repositories (whether
  this also works from the setup script: see below). No token is in the VM.

The measured state of the second route (reprobuild-pm
`Measurements/2026-12-10-Reprobuild-Bundle-Cloud-Probe.md`, one session on 2026-12-10): in a
**running** session the contents API answered 200 through the proxy and served a 64 MiB part in
4 s, and the whole restore took about a minute. Whether the proxy also authenticates during the
**setup-script phase** was not testable from inside a session; the script's own comment says the
API answers 403 there. The probe also records that the full bundle hands a session private trees
it was never granted (`infra` at `live`, several `-pm` repositories), which is decision D-X-5's
subject and independent of how the bytes are fetched.

## 2. The services

Each row was read from the vendor's documentation on 2026-12-11; a cell marked _unverified_ rests on
a forum post, a secondary source or an inference, and is the first thing to check before relying
on it.

| Service                    | Setup phase                                                        | Secret store                                                                                        | Setup can read secrets                                                                             | Agent can read secrets                             | Workload identity                                                                    | Egress during setup                                      |
| -------------------------- | ------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------- | -------------------------------------------------- | ------------------------------------------------------------------------------------ | -------------------------------------------------------- |
| Claude Code cloud          | Setup script as root, snapshot reused about 2 days                 | Environment variables (readable by every environment user); **network secrets** held outside the VM | **No**: variables are not set yet, and network secrets are never attached to setup-script requests | Variables yes; network secrets never enter the VM  | None documented for Anthropic-hosted sessions                                        | The environment's access level; GitHub through its proxy |
| OpenAI Codex cloud         | Setup script, then maintenance script; container cached up to 12 h | Environment variables and **Secrets** (extra encryption, decrypted only for task execution)         | **Yes**                                                                                            | **No**: secrets are removed before the agent phase | None documented                                                                      | Yes; agent-phase internet is off by default              |
| Cursor cloud agents        | `install` in `.cursor/environment.json` builds a disk image        | Dashboard secrets (environment-scoped)                                                              | **Yes**                                                                                            | Yes                                                | **OIDC**: 5-minute JWTs from `/run/cursor/api.sock`, issuer `https://api.cursor.com` | Not documented on the setup page                         |
| GitHub Copilot cloud agent | `copilot-setup-steps.yml`, a GitHub Actions job                    | **Agents** secrets (repository or organization)                                                     | **Yes**, as environment variables                                                                  | Yes; masked in session logs                        | **GitHub Actions OIDC** (`id-token: write`, used in GitHub's Azure login sample)     | Setup steps are outside the agent firewall               |
| Google Jules               | Setup script; snapshot after a successful run                      | Repository environment variables; a secret type is reported but _unverified_                        | _Unverified_                                                                                       | When the task enables them                         | None documented                                                                      | Implied by dependency installs, not documented           |
| Devin                      | Blueprint (`environment.yaml`) and machine snapshot                | Secrets tab (organization, repository, session; enterprise-wide)                                    | Yes, during builds                                                                                 | Yes                                                | None documented                                                                      | Yes                                                      |

What the table means for each service:

- **Claude Code cloud** is the hard case. A setup script cannot hold a credential except by writing
  it into the script text, where every user of the environment can read it. Two credential paths
  exist, and both start only after the setup script: the GitHub proxy (repository-scoped to the
  attached repositories, and the real token never enters the VM) and network secrets, which the
  agent proxy attaches to requests for listed hosts and never to GitHub, the Anthropic API, public
  registries or setup-script requests. A private artifact therefore arrives either through the
  GitHub proxy for an attached repository, or from a non-GitHub host with a network secret, in
  both cases from a SessionStart hook or the session's first step rather than from the setup
  script; consequently it is not part of the cached snapshot and is fetched once per VM.
- **Codex cloud** fits a setup-time fetch exactly: the secret is in the setup script's environment
  and gone before the agent runs, so a prompt-injected agent cannot read it. The cache (up to 12 h)
  keeps the fetched files, so the fetch runs about twice a day per environment.
- **Cursor** needs no stored secret at all: the install script mints a short-lived OIDC token
  whose claims (`team_id`, `environment_id`, `repo_urls` with `repo_count`, `cloud_agent_id`,
  `agent_runtime`) a relying party can authorize on. The audience is whatever the caller asks for,
  so the relying party must reject unexpected audiences. The token socket is also available to the
  agent, so any process in the VM can mint one.
- **Copilot** offers both a secret and GitHub's own OIDC. A token minted in `copilot-setup-steps`
  carries `repository`, `environment` and `job_workflow_ref` claims; the setup file is editable by
  anyone with write access, so GitHub recommends protecting it with rulesets or CODEOWNERS.
- **Jules** and **Devin** offer environment-variable secrets only; Devin documents that a command
  which writes a secret into a file during setup leaves it in the snapshot.

**An observation, not a finding.** On 2026-12-11 `cursor.com/docs/cloud-agent/*` redirected to
`docs.grok.com/build/agents-window/cloud-agent/*`, pages branded "Grok Build" that still describe
`.cursor/environment.json`, `api.cursor.com` and `CURSOR_AGENT_SOCKET`. The identity mechanism is
the same under both names; which product name to use is outside this research.

## 3. Constraints

From the operator's brief and the workspace's credential rules:

1. No credential is committed, to any repository, in any form.
2. No token appears in a file, a log or a chat transcript, including the setup script's text and
   the session's environment variables where other users can read them.
3. Every credential is revocable without republishing the artifacts.
4. Least privilege: a credential reads one artifact family and nothing else; it cannot list,
   write or reach any other repository.
5. Artifacts are verified against a digest the fetcher already holds, so a substituted artifact is
   refused whatever the transport.

## 4. Designs

### 4.1 A fine-grained GitHub token per service

A fine-grained personal access token (or, better, a GitHub App installation token minted
elsewhere) with **Contents: read** on `metacraft-labs/devshell-bundles` alone, stored as each
service's secret: Codex Secrets, Copilot Agents secret, Cursor dashboard secret, Devin secret, Jules
variable. Claude Code uses the attached-repository proxy instead, since its setup script cannot
read a secret.

- **For:** no new service; works today wherever setup reads a secret.
- **Against:** a long-lived bearer credential in five vendors' stores; on Cursor, Copilot, Devin
  and Jules the agent can read it, so a prompt injection can exfiltrate it within the egress
  allowlist; a fine-grained token is a person's, and expires (organization policy), so rotation
  is a calendar job across five stores; on Claude Code the fetch cannot run in the setup script,
  so the bundle is not in the snapshot.

### 4.2 An artifact gateway that issues short-lived URLs

A small HTTPS endpoint on the fleet's public hub. A setup script presents a per-service
credential; the gateway checks it, applies a policy (which artifact families this caller may
read), and answers with a pre-signed URL into the object store (R2 or S3) valid for a few
minutes and for one object, or with a redirect to it. The bundle stays in a private bucket with no
public hostname. Per service:

| Service      | How the caller authenticates                                                                                               | Where the long-lived credential lives                   |
| ------------ | -------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------- |
| Cursor       | OIDC JWT, `aud` set to the gateway's URL; the gateway checks `iss`, signature (JWKS), `aud`, `exp`, `team_id`, `repo_urls` | Nowhere                                                 |
| Copilot      | GitHub Actions OIDC JWT; the gateway checks `repository`, `environment`, `job_workflow_ref`                                | Nowhere                                                 |
| Codex        | A gateway key as a Codex **Secret**, so it is gone before the agent phase                                                  | Codex's secret store, readable only by the setup script |
| Claude Code  | A gateway key as a **network secret** bound to the gateway's host; the fetch runs from the SessionStart hook               | Anthropic's agent proxy, never the VM                   |
| Jules, Devin | A gateway key as a secret environment variable                                                                             | The vendor's store, readable by the agent               |

- **For:** two services need no stored secret; on Codex and Claude Code the agent never sees the
  key; every key is the gateway's, so revoking one is one row, not a GitHub token hunt; the gateway
  logs each issue (who, which artifact, when) and can rate-limit; artifacts no longer depend on
  GitHub's per-repository proxy rules, and on Claude Code the network secret works for any host the
  gateway uses.
- **Against:** a deployed service, so it needs the security milestones of
  `metacraft-dev-guidelines` `policies/deployment-security-architecture.md` (MS-1) before it holds
  a private bucket, and it waits for the infrastructure hold of 2026-12 to lift; a pre-signed URL is
  a bearer capability for its lifetime (minutes), so it must not be logged; on Claude Code the fetch
  still cannot run in the setup script.

### 4.3 OIDC federation into the cloud provider directly

Cursor's and Copilot's OIDC tokens exchanged with the object store's identity federation (AWS STS
`AssumeRoleWithWebIdentity`, for example) for a role that reads one prefix, with no gateway. It
covers only the two services that mint OIDC tokens; the others still need 4.2 or 4.1.

### 4.4 Encrypted public artifacts

Publish the bundle encrypted (with `age`) at a public URL and give each service the decryption
key as a secret. Rejected: the key is as long-lived as the ciphertext it opens, revoking it means
re-encrypting and republishing every artifact, and anyone who ever held the key can decrypt every
copy already downloaded.

## 5. Threats

| Threat                                                        | 4.1 GitHub token                                  | 4.2 Gateway                                                                                                                                                                                                   |
| ------------------------------------------------------------- | ------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A prompt-injected agent reads the credential and sends it out | Possible on four services                         | Impossible on Codex and Claude Code; on Cursor nothing is stored but the agent can mint a token (bounded by policy); on Copilot it is unverified whether the agent can mint one; possible on Jules and Devin. |
| The credential is written into a snapshot or a log            | Possible if a script echoes it or writes `.netrc` | Same for the key; a pre-signed URL in a log expires in minutes                                                                                                                                                |
| Another user of a shared environment uses the credential      | Yes                                               | Yes, through the same environment; audited per issue                                                                                                                                                          |
| A leaked credential reads more than the artifacts             | Limited to one repository                         | Limited to the artifact families in the gateway's policy                                                                                                                                                      |
| Revocation                                                    | Per token, per store                              | One row in the gateway                                                                                                                                                                                        |
| A substituted or truncated artifact                           | Refused by the digest check (constraint 5)        | Same                                                                                                                                                                                                          |
| The gateway itself is compromised                             | —                                                 | Mitigated by MS-1 hardening; it holds only a read-only key to one bucket                                                                                                                                      |

Two threats are outside both designs and belong to other decisions:

- **What the bundle contains.** A fetch that works hands every session the private trees in the
  bundle, whoever started it (D-X-5, and the probe's "Left open").
- **The setup script's own integrity.** A setup script fetched from the artifact store must be
  verified against a digest pinned in the environment's setup text, or an attacker who can write
  the store runs code as root in every environment.

## 6. Recommendation

A proposal for the operator, recorded as Decision Needed CPAF-D1 in the spec: build the gateway of
4.2, with Cursor and Copilot on OIDC, Codex on a setup-only secret and Claude Code on a network
secret, and use 4.1's per-service read-only tokens only as a stopgap until the gateway passes its
security milestones. The attached-repository proxy route stays the Claude Code fallback that works
today, from the SessionStart hook.

## 6a. The operator's answer

On 2026-12-11 the operator answered CPAF-D1 differently from §6's recommendation: secrets may be
embedded in setup scripts, private binaries go to GitHub release assets, and each setup script gets
a token in the way most appropriate for its service; creating, uploading and accessing artifacts
are orthogonal operations a workspace defines, with Agent Harbor shipping implementations; setup
scripts are managed through each service's means, or browser automation. The spec records the
answer as CPAF-AREQ2 and keeps §4.2's gateway as a later implementation of the access operation. On
CPAF-D2 the operator ruled out manual rotation and accepted a GitHub App: installation tokens
refreshed by the fleet where a service's API can write its secret, and a long-lived credential
scoped to the artifact repository elsewhere (CPAF-AREQ3).

## 7. Sources

- Claude Code: [Configure cloud environments](https://code.claude.com/docs/en/cloud-environments)
  (§ Set environment variables, § Add network secrets, § GitHub proxy, § Setup scripts).
- Codex: [Cloud environments](https://developers.openai.com/codex/cloud/environments) (now served
  at learn.chatgpt.com); the staff reply in
  [Codex best practices for persistent secrets](https://community.openai.com/t/codex-best-practices-for-persistent-secrets/1286607).
- Cursor: [Cloud environment setup](https://cursor.com/docs/cloud-agent/setup),
  [OIDC tokens](https://cursor.com/docs/cloud-agent/identity).
- GitHub Copilot:
  [Configure secrets and variables](https://docs.github.com/en/copilot/how-tos/copilot-on-github/customize-copilot/customize-cloud-agent/configure-secrets-and-variables),
  [Customize the agent environment](https://docs.github.com/en/copilot/how-tos/use-copilot-agents/coding-agent/customize-the-agent-environment),
  [Customize the agent firewall](https://docs.github.com/en/copilot/how-tos/use-copilot-agents/coding-agent/customize-the-agent-firewall),
  and the `id-token: write` sample in [github/docs#41066](https://github.com/github/docs/pull/41066/files).
- Jules: [Environment setup](https://jules.google/docs/environment/),
  [changelog 2025-10-01](https://jules.google/docs/changelog/2025-10-01).
- Devin: [Repo setup](https://docs.devin.ai/onboard-devin/repo-setup).
- Internal: `metacraft-labs/infra` `scripts/devshell-bundles/README.md`; reprobuild-pm
  `Measurements/2026-12-10-Reprobuild-Bundle-Cloud-Probe.md`; the campaign's decision record,
  D-X-4 and D-X-5.
