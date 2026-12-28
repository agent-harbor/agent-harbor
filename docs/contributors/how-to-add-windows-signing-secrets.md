# How to Add the Windows Signing Secrets

<!-- cspell:words osslsigncode -->

This guide adds the secrets that let a release sign its Windows installers.
Until they exist, **no release can be installed through the Windows install
script** (`irm https://install.agent-harbor.com/windows | iex`): the script
installs only an MSI whose Authenticode signature is valid, timestamped and
Agent Harbor's, and a release without signing publishes no MSI on
`downloads.agent-harbor.com/windows/` at all.

**Audience:** release engineers and the infrastructure owner. Setting up the
Azure side (the Artifact Signing account, the identity validation, the
certificate profile and the app registration) is Part 2 of
[How to Set Up Production Code Signing](how-to-set-up-production-code-signing.md);
this guide starts where that one ends, with the values in hand, and covers
how they reach CI.

## What the release does with them

`release.yml` reads six repository secrets in `build-windows-x64` and
`build-windows-arm64`:

| Secret                        | Value                                                                     |
| ----------------------------- | ------------------------------------------------------------------------- |
| `AZURE_CODE_SIGNING_ENDPOINT` | The account's regional endpoint, e.g. `https://eus.codesigning.azure.net` |
| `AZURE_CODE_SIGNING_NAME`     | The Artifact Signing account name                                         |
| `AZURE_CERT_PROFILE_NAME`     | The certificate profile name                                              |
| `AZURE_TENANT_ID`             | The Entra ID tenant of the app registration                               |
| `AZURE_CLIENT_ID`             | The app registration's client ID                                          |
| `AZURE_CLIENT_SECRET`         | The app registration's client secret                                      |

The first step of each Windows job, "Decide Windows signing"
(`scripts/windows-signing-gate.sh`), switches on with them:

| Run                                    | Secrets present | Result                                                                                     |
| -------------------------------------- | --------------- | ------------------------------------------------------------------------------------------ |
| Release tag (`v*` push, not a dry run) | all six         | Signs, then "Verify the installers are signed and timestamped" must pass, or the job fails |
| Release tag                            | some, not all   | **Fails at once**: the release would publish unsigned installers                           |
| Release tag                            | none (today)    | Builds unsigned installers with a warning; `publish` keeps them off channel 3              |
| Dry run or other dispatch              | any             | Signs exactly when `AZURE_CODE_SIGNING_ENDPOINT` is set, as before                         |

When the installers verify, the job's `signed` output is `true`, and
`publish` runs `scripts/upload-windows-cloudflare.sh`, which writes
`windows/v<ver>/AgentHarbor-<ver>-x64.msi`, `windows/v<ver>/SHA256SUMS` and,
last, `windows/latest/SHA256SUMS`.

## Where the values live: age files in the infra repository

The values are never stored in this repository, in a developer's keychain, or
in any plaintext file. Agent Harbor's GitHub Actions secrets are managed as
age-encrypted files by the GitHub governance root of the infra repository
`agent-harbor/infra`, in `bootstrap/github/agent-harbor-governance-prod/`.
Its `secrets/manifest.nix` already declares this repository's other release
credentials (Cloudflare and R2, Apple, GPG). Terraform renders each secret
that has an age file into the repository's Actions secrets, so nobody pastes
a value into GitHub's web form.

This is `agent-harbor/infra`, not `metacraft-labs/infra`. The governance
root of `metacraft-labs/infra` (`metacraft-governance-secrets-prod`) manages
only the `metacraft-labs` organisation's repositories. This repository is in
the `agent-harbor` organisation, so its secrets are declared in
`agent-harbor/infra`. Both roots use the same age and agenix workflow.

Read that repository's `docs/runbooks/GitHub-Secret-Rotation.runbook.md`
first: it is the authoritative procedure (manifest, rotation groups, `just`
targets, recipients, verification). The Windows-specific part is below.

### Step 1: Declare the credential set

In `bootstrap/github/agent-harbor-governance-prod/secrets/`, in a pull
request to the infra repository:

1. `manifest.nix`: add the six secrets above as repository secrets of
   `agent-harbor/agent-harbor`, in one new rotation group, for example
   `windows-release-signing`. They are one credential set: the client secret
   belongs to the app registration, which holds the `Artifact Signing
Certificate Profile Signer` role on that account and profile, so they must
   rotate together.
2. `consumers.nix`: describe the group: the issuer (Azure Artifact Signing
   and Entra ID), the consumer (`release.yml` `build-windows-x64` and
   `build-windows-arm64`), and the validation (a release dry run signs, and
   then a release tag's "Verify the installers are signed and timestamped"
   passes).
3. Add a `just` rotation target for the group, as the Runbook's "Just Target
   Contract" requires, so that the next rotation is one command.

### Step 2: Write the age files

Run the group's intake target (or `just github-secret-rotation-intake
--group windows-release-signing`). It opens `agenix` for each secret, with
`secrets.nix` as the recipient rule file, and writes
`secrets/actions/repos/agent-harbor/<NAME>.age`. Enter the values from Part 2
of [How to Set Up Production Code Signing](how-to-set-up-production-code-signing.md)
(Steps 2, 5 and 6). Do not echo them, put them in a shell history, or paste
them into a chat or a pull request.

Then `just github-governance-secrets-render`, commit the `.age` files and the
two generated files, and have a human run the reviewed governance Terraform
plan and apply. Verify with the infra repository's `just
test-github-secret-manifest`, and in this repository with
`gh secret list --repo agent-harbor/agent-harbor` (it lists names only).

### Step 3: Prove signing with a dry run

Dispatch `release.yml` with `dry_run: true` on the release branch. With
`AZURE_CODE_SIGNING_ENDPOINT` present, the build step signs every binary
inside electron-builder (`build-resources/customSign.cjs`, which runs
`scripts/sign-windows-local.sh --sign-file`), and "Verify the installers and
the binaries inside them are signed" checks the installers and every PE file
they install. The run keeps the checksums and that result
(`windows-x64-signing-record`) for a day, not the signed installers.
A dry run takes about 12 hours on one of the two Windows slots, so schedule
it; do not repeat it to confirm a result you already have.

### Step 4: After the first signed release

Two values are only known from the first signed MSI, and the install script
pins both (`install/install.ps1`, the constants at its top):

- `$AhPublisherOrganization`: the signer certificate subject's `O=`. It must
  read `Schelling Point Labs Inc` (operator decision of 2026-11-21). If the
  identity validation produced another spelling, stop: the decision is the
  operator's, not a code change.
- `$AhPublisherIdentityEku`: the account's durable identity EKU, an OID under
  `1.3.6.1.4.1.311.97.`, the same in every certificate the account is issued.
  It is empty today, which makes the script refuse every MSI. Read it from
  the signed MSI on a Windows host:

  ```powershell
  (Get-AuthenticodeSignature '.\Agent Harbor 0.7.0.msi').SignerCertificate.Extensions |
    Where-Object { $_.Oid.Value -eq '2.5.29.37' } |
    ForEach-Object { $_.EnhancedKeyUsages } | Format-Table Value, FriendlyName
  ```

  or on Linux: `osslsigncode extract-signature -in <msi> -out sig.p7` and
  `openssl pkcs7 -inform DER -in sig.p7 -print_certs -text`. Take the OID
  that is not a standard code-signing EKU (`1.3.6.1.5.5.7.3.3`) and not the
  lifetime-signing EKU.

Set the constant in a pull request with the evidence (the release, the
command and its output), and run `just test-install-script-windows-unit`.

`/windows` goes live by itself after that: `release.yml`
`generate-install-script` deploys the PowerShell script only when
`https://downloads.agent-harbor.com/windows/latest/SHA256SUMS` answers 200 and
the EKU constant is set, and then checks the live `/windows` with
`tests/install_script_windows_served_test.py`. The first signed release's own
run deploys the install script before its `publish` job uploads the MSIs, so
`/windows` goes live with the next release, or earlier by re-running that
run's "Generate install script" job.

## How the Azure Artifact Signing path differs from a certificate file

Artifact Signing has **no certificate file and no private key to store**. The
key lives in Microsoft's HSMs; CI authenticates as the app registration and
asks the service to sign. So what is age-encrypted is the client secret and
the five names, not a certificate. The certificate itself is issued afresh
by the service and lasts a few days, which is why the install script pins the
subject's `O=` and the durable identity EKU, never a thumbprint, and requires
a timestamp, without which a signature stops validating when its short-lived
certificate expires.

A certificate bought from a certificate authority is different, and the
release does not support it in CI today:

- Since June 2023 a publicly trusted code-signing key must be generated and
  kept in a hardware security module, so such a certificate cannot be
  exported as a `.pfx` for CI. `WIN_CSC_LINK` and `WIN_CSC_KEY_PASSWORD`
  (`scripts/sign-windows-local.sh`'s local mode) are for the self-signed
  development certificate of `just user-setup` only.
- Using a CA certificate in CI means a cloud HSM or key-vault signing service
  and a change to `release.yml`'s signing step and to
  `scripts/windows-signing-gate.sh`, whose six names are the Azure ones. That
  is a change to review on its own, not part of adding secrets.
- The install script's pins would change too: the identity EKU is specific to
  Artifact Signing, and a CA certificate would be pinned by its subject
  instead, through a specification change.

## Rotating and revoking

Rotate the client secret before it expires (Entra ID shows its expiry), with
the group's rotation target: create the new secret, write its age file, apply,
prove it with a dry run, then delete the old secret in Entra ID. The account,
the identity validation and the certificate profile do not change in a
rotation, so the identity EKU and the install script stay as they are.

If the client secret leaks, delete it in Entra ID first, then rotate. A leaked
secret can sign files as Agent Harbor: also review the account's signing logs
in the Azure portal.

## References

- [Artifact Signing (formerly Trusted Signing) documentation](https://learn.microsoft.com/azure/trusted-signing/)
- [Artifact Signing certificate management: the durable identity EKU](https://learn.microsoft.com/azure/trusted-signing/concept-certificate-management)
- [CA/Browser Forum Baseline Requirements for Code Signing Certificates](https://cabforum.org/working-groups/code-signing/requirements/)
- [age](https://age-encryption.org/) and [agenix](https://github.com/ryantm/agenix)
- [Get-AuthenticodeSignature](https://learn.microsoft.com/powershell/module/microsoft.powershell.security/get-authenticodesignature)
- [How to Set Up Install Script Hosting](how-to-set-up-install-script-hosting.md)
