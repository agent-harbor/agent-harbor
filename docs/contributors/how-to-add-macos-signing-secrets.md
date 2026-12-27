# How to Add the macOS Signing Secrets

<!-- cspell:words agenix notarytool provisionprofile ProvisionedDevices -->

This guide puts the macOS signing credentials under the age and agenix rule of
the infra repository. It covers three things:

- the **Developer ID** certificate that release CI uses, and the credentials
  for Apple's notary service;
- the **Developer ID provisioning profiles** of the host app and the FSKit
  extension;
- the **Apple Development** certificate and development provisioning
  profiles for the emergency lane, which must list the device ID of every
  fleet Mac.

**Audience:** release engineers and the infrastructure owner. Creating the
Apple-side objects (the certificate, the App Store Connect API key, the
entitlement requests and the profiles) is Part 1 of
[How to Set Up Production Code Signing](how-to-set-up-production-code-signing.md).
This guide starts once you have those objects, and covers how they are stored
and how they reach CI. The Windows counterpart is
[How to Add the Windows Signing Secrets](how-to-add-windows-signing-secrets.md).

## Where things stand (2026-11-21)

| Credential set                                                                                                                                                                                       | In GitHub Actions secrets                    | Age file in infra | Used by                                                              |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------- | ----------------- | -------------------------------------------------------------------- |
| Developer ID and notarization: `PROD_MACOS_CERTIFICATE`, `PROD_MACOS_CERTIFICATE_PWD`, `PROD_MACOS_SIGNING_IDENTITY`, `APPLE_TEAM_ID`, `NOTARY_API_KEY`, `NOTARY_API_KEY_ID`, `NOTARY_API_ISSUER_ID` | yes, set by hand on 2026-02-19 to 2026-02-21 | **no**            | `release.yml` `build-macos` (v0.6.17 signed and notarized with them) |
| Developer ID profiles: `PROVISION_PROFILE_APP`, `PROVISION_PROFILE_EXTENSION`                                                                                                                        | yes, set by hand on 2026-02-19               | **no**            | `release.yml` `build-macos`                                          |
| Apple Development certificate and development profiles (emergency lane)                                                                                                                              | **no**                                       | **no**            | nothing yet: the emergency lane is planned                           |

The production set works, but it is not managed:

- the infra manifest declares the nine secrets in rotation group
  `apple-release-signing` as inventory only;
- no `.age` file holds their values;
- Terraform does not render them;
- nobody can rotate them, or recover them, from infra.

GitHub never shows a secret's value again, so these values cannot be read back
from GitHub to create the age files. They must come from their source, as
Step 2 describes.

## The rule: age files in the infra repository, never a Keychain

The signing material this guide covers is never stored in this repository,
in a developer's Keychain, on a fleet host, or in any plaintext file. A
developer's personal Apple Development certificate, which signs only that
developer's local builds (FSKit, the development VM), is not this material:
[How to Set Up Code Signing for FSKit Development](how-to-set-up-code-signing-for-fskit-development.md)
covers it. Agent Harbor's GitHub
Actions secrets are managed as age-encrypted files by the GitHub governance
root of `agent-harbor/infra`, in `bootstrap/github/agent-harbor-governance-prod/`.
Terraform renders each secret that has an age file into the repository's
Actions secrets. Nobody types a value into GitHub's web form.

That repository's `docs/runbooks/GitHub-Secret-Rotation.runbook.md` is the
authoritative procedure: the manifest, rotation groups, `just` targets,
recipients and verification. Read it first. The macOS-specific steps are
below.

A CI job uses the material only under the runner's temporary directory: a PEM
for `rcodesign --pem-source`, and a temporary keychain under `RUNNER_TEMP` for
the one `codesign` call that `rcodesign` cannot make. The job removes both when
it ends. The fleet's app is signed in CI too, so no fleet Mac ever holds a
signing key.

## Step 1: Declare the credential sets

Make these changes in `bootstrap/github/agent-harbor-governance-prod/secrets/`,
through a pull request to the infra repository.

1. **Production (`apple-release-signing`).** The nine secrets are already
   declared in `manifest.nix`, and their group is already described in
   `consumers.nix`. Add the fleet signing job as a second consumer once it
   exists, and add the group's `just` rotation target (the runbook's "Just
   Target Contract" asks for a composite target, because the certificate,
   its password, the profiles, the team ID and the notary key must agree).
2. **Development (`apple-development-signing`, new).** Declare these as
   repository secrets of `agent-harbor/agent-harbor`, in one new rotation
   group:

   | Secret                            | Value                                                                             |
   | --------------------------------- | --------------------------------------------------------------------------------- |
   | `DEV_MACOS_CERTIFICATE`           | Base64-encoded Apple Development `.p12` (certificate and key)                     |
   | `DEV_MACOS_CERTIFICATE_PWD`       | Its password                                                                      |
   | `DEV_PROVISION_PROFILE_APP`       | Base64-encoded development profile of `com.agentharbor.AgentHarbor`               |
   | `DEV_PROVISION_PROFILE_EXTENSION` | Base64-encoded development profile of `com.agentharbor.AgentHarbor.AgentHarborFS` |

   The names are a proposal. The emergency lane that reads them is not built
   yet, and its design, including whether it runs in CI or on a Mac, is
   awaiting the operator's decision. Confirm the names with that lane before
   you declare them. In `consumers.nix`, list the consumer, and as the
   validation: "a development-signed build launches on a fleet Mac listed in
   the profile, and its FSKit extension is enabled".

## Step 2: Write the age files

Run the group's intake target, or
`just github-secret-rotation-intake --group apple-release-signing`. It opens
`agenix` for each secret, with `secrets.nix` as the recipient rule file, and
writes `secrets/actions/repos/agent-harbor/<NAME>.age`. Do not echo the
values, keep them in shell history, or paste them into a chat or a pull
request.

Where each value comes from:

- **The Developer ID `.p12`.** Export it as Part 1, Step 1 of the production
  guide describes, re-packaged with modern encryption, then base64-encode it.
  Export it from the Mac where the certificate was created. Then remove the
  identity from that Mac's Keychain once the age file exists and a signed
  build has succeeded with it.
- **The App Store Connect API key (`.p8`).** Apple lets you download it only
  once. If the original file is not held by the person who created the key,
  issue a new key. Write the new key's age files, prove notarization with a
  dry run, and only then revoke the old key in App Store Connect.
- **The identity string, team ID, key ID and issuer ID.** These are not
  secret material, but they belong to the same set and rotate with it. The
  identity is `Developer ID Application: <Company> (22N368X833)`. It must
  match the certificate's common name exactly.
- **The profiles.** Download them from the developer portal (Step 3 below
  covers the development ones) and base64-encode them.

Then run `just github-governance-secrets-render`, commit the `.age` files and
the two generated files, and have a human run the reviewed governance
Terraform plan and apply. Check the manifest with the infra repository's
`just test-github-secret-manifest`. In this repository, run
`gh secret list --repo agent-harbor/agent-harbor`, which lists names and
update times only. Every secret in the set should show the time of the apply.

## Step 3: The development profiles must list every fleet Mac

A development-signed app that claims restricted entitlements, such as the
FSKit ones, launches only on a Mac whose device ID is in the development
provisioning profile that is embedded in it. Elsewhere, AMFI refuses to
launch it. Any build that the emergency lane signs with Apple Development keys
therefore works only on the Macs listed in those profiles. On any other Mac,
install the last CI-signed app instead.

For each fleet Mac:

1. Read its provisioning UDID. On Apple Silicon this differs from the hardware
   UUID:

   ```bash
   system_profiler SPHardwareDataType | grep "Provisioning UDID"
   ```

2. Register it in the
   [Apple Developer portal > Devices](https://developer.apple.com/account/resources/devices/list)
   (platform macOS), named after the host (`m1`, `m3`, `m4`, ...).

Then regenerate both development profiles (host app and extension), with every
fleet device and the Apple Development certificate selected. Download them and
write them to their age files (Step 2). Check that a profile lists a device:

```bash
security cms -D -i AgentHarborFS.provisionprofile > profile.plist
/usr/libexec/PlistBuddy -c "Print :ProvisionedDevices" profile.plist
/usr/libexec/PlistBuddy -c "Print :ExpirationDate" profile.plist
rm profile.plist
```

Do this again whenever a Mac joins the fleet: register it, regenerate the
profiles and rotate their age files. A Mac added to the portal but not to a
regenerated profile is still refused.

Developer ID profiles are not device-bound, so the production set does not
change when the fleet changes.

## Step 4: Prove each set

- **Production.** Dispatch `release.yml` with `dry_run: true`. Its
  `build-macos` job must pass "Sign App Bundle" and "Verify Signatures
  (dry-run, skip notarization)"; the run keeps the `macos-signing-record`
  artifact for a day, not the signed files. A
  full release must also pass "Notarize" and "Staple Notarization Ticket". On
  the signed app, `spctl --assess --type execute -vv` prints
  `source=Notarized Developer ID`.
- **Development.** Once the emergency lane exists, sign a build with it on a
  listed fleet Mac, install it, and check that the FSKit extension is listed
  and enabled (`pluginkit -m -v -i com.agentharbor.AgentHarbor.AgentHarborFS`).

## Rotating and revoking

Rotate a whole group at once with its rotation target:

1. Create the replacement objects in the Apple Developer account.
2. Write their age files and apply.
3. Prove them with Step 4.
4. Only then revoke the old certificate or API key.

Developer ID Application certificates last five years. Check the profiles'
`ExpirationDate` (Step 3) at each rotation.

If the Developer ID private key leaks, revoke the certificate in the Apple
Developer account at once, then rotate. Revoking it does not invalidate
software that was notarized before the revocation date, but a leaked key can
sign software as Agent Harbor. If the notary API key leaks, revoke it in App
Store Connect.

## References

- [Apple: Signing Mac Software with Developer ID](https://developer.apple.com/developer-id/)
- [Apple: Notarizing macOS software before distribution](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution)
- [Apple: Register a single device](https://developer.apple.com/help/account/register-devices/register-a-single-device/)
- [Apple: Create a development provisioning profile](https://developer.apple.com/help/account/manage-profiles/create-a-development-provisioning-profile/)
- [rcodesign (apple-codesign)](https://gregoryszorc.com/docs/apple-codesign/main/)
- [age](https://age-encryption.org/) and [agenix](https://github.com/ryantm/agenix)
- [How to Set Up Code Signing for FSKit Development](how-to-set-up-code-signing-for-fskit-development.md)
