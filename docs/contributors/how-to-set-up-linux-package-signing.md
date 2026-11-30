# How to Set Up Linux Package Signing

This guide explains how to configure GPG signing for Linux packages (.deb and .rpm)
so that release builds of Agent Harbor are properly signed and can be verified by
users and package managers.

**Audience:** Team admins and release engineers setting up the CI/CD pipeline.
For general release workflow information, see the
[Release Checklist](../Release-Checklist.md).

## Overview

Linux package signing uses GPG (GNU Privacy Guard) to cryptographically sign
packages and repository metadata. This allows users to verify that packages:

1. Come from the Agent Harbor team (authenticity)
2. Have not been modified since signing (integrity)

The signing key is generated once and stored securely in GitHub Secrets. The
CI/CD pipeline uses this key to sign packages during the release process.

```
 GPG Key Generation (one-time)
┌────────────────────────────────────────────────────────────────────────────┐
│ Generate key  →  Export private key  →  Store in GitHub Secrets           │
│   (4096-bit)     (base64-encoded)       GPG_SIGNING_KEY, GPG_KEY_ID        │
└────────────────────────────────────────────────────────────────────────────┘

 Release Workflow (automated)
┌────────────────────────────────────────────────────────────────────────────┐
│ Import key  →  Sign .deb  →  Sign .rpm  →  Sign repo  →  Upload           │
│ from secret    (dpkg-sig)    (rpm --sign)   metadata     to R2            │
└────────────────────────────────────────────────────────────────────────────┘
```

## Prerequisites

| Requirement             | Notes                                             |
| ----------------------- | ------------------------------------------------- |
| GPG 2.x installed       | `gpg --version` (included in Nix dev shell)       |
| GitHub repository admin | For managing repository secrets                   |
| Secure workstation      | Key generation should happen on a trusted machine |

## Step 1 — Generate the GPG Signing Key

> **Important:** Only one person (typically the team admin) needs to generate
> this key. It is shared via GitHub Secrets — not distributed to individual
> developers.

### Generate the Key

```bash
# Generate a new GPG key for package signing
gpg --full-generate-key
```

When prompted, select the following options:

| Prompt     | Recommended Value                                       |
| ---------- | ------------------------------------------------------- |
| Key type   | `RSA and RSA` (option 1)                                |
| Key size   | `4096` bits                                             |
| Expiration | `0` (no expiration) or `2y` (for key rotation schedule) |
| Real name  | `Agent Harbor Signing Key`                              |
| Email      | `security@agent-harbor.com`                             |
| Passphrase | Strong passphrase (will be stored in GitHub Secrets)    |

### Verify the Key Was Created

```bash
# List your GPG keys
gpg --list-keys --keyid-format long "Agent Harbor Signing Key"
```

Example output:

```
pub   rsa4096/ABCD1234EFGH5678 2024-01-15 [SC]
      Key fingerprint = ABCD 1234 EFGH 5678 IJKL 9012 MNOP 3456 QRST 7890
uid                 [ultimate] Agent Harbor Signing Key <security@agent-harbor.com>
sub   rsa4096/WXYZ9876UVWX5432 2024-01-15 [E]
```

The **40-character fingerprint** (with spaces removed) is your key ID:
`ABCD1234EFGH5678IJKL9012MNOP3456QRST7890`

### Export the Private Key for CI

```bash
# Export the key fingerprint (remove spaces)
export GPG_KEY_ID="ABCD1234EFGH5678IJKL9012MNOP3456QRST7890"

# Export the private key in ASCII armor format
gpg --armor --export-secret-keys "$GPG_KEY_ID" > agent-harbor-signing-key.asc

# Base64-encode for GitHub Secrets (single line, no wrapping)
base64 -w0 agent-harbor-signing-key.asc > gpg-key-base64.txt

# Verify the base64 output (should be a long single line)
wc -l gpg-key-base64.txt  # Should output: 0 gpg-key-base64.txt
```

### Export the Public Key for Users

```bash
# Export the public key (this will be published in repositories)
gpg --armor --export "$GPG_KEY_ID" > gpg-key.asc

# Verify the public key
gpg --show-keys gpg-key.asc
```

### Secure Storage

> **Security:** The private key is extremely sensitive. Follow these practices:
>
> - Store `agent-harbor-signing-key.asc` in a secure password manager or vault
> - Never share it via email, Slack, or unencrypted storage
> - Delete temporary files after uploading to GitHub Secrets
> - Consider keeping a backup in a secure offline location

```bash
# After uploading to GitHub Secrets, securely delete the files
shred -u agent-harbor-signing-key.asc gpg-key-base64.txt
```

## Step 2 — Configure GitHub Secrets

Add these secrets to the GitHub repository (Settings > Secrets and variables >
Actions):

| Secret            | Value                                 | How to Obtain                          |
| ----------------- | ------------------------------------- | -------------------------------------- |
| `GPG_SIGNING_KEY` | Contents of `gpg-key-base64.txt`      | Base64-encoded private key from Step 1 |
| `GPG_KEY_ID`      | 40-character fingerprint (no spaces)  | `gpg --list-keys --keyid-format long`  |
| `GPG_PASSPHRASE`  | Passphrase used during key generation | From key generation (Step 1)           |

### Adding Secrets via GitHub UI

1. Go to your repository on GitHub
2. Navigate to **Settings** > **Secrets and variables** > **Actions**
3. Click **New repository secret**
4. Add each secret:
   - Name: `GPG_SIGNING_KEY`
   - Secret: Paste the entire contents of `gpg-key-base64.txt`
5. Repeat for `GPG_KEY_ID` and `GPG_PASSPHRASE`

### Adding Secrets via GitHub CLI

```bash
# Using gh CLI
gh secret set GPG_SIGNING_KEY < gpg-key-base64.txt
gh secret set GPG_KEY_ID --body "$GPG_KEY_ID"
gh secret set GPG_PASSPHRASE --body "your-passphrase-here"
```

## Step 3 — Publish the Public Key

The public key must be available for users to download and verify packages.

### Include in Repository Builds

The release workflow automatically includes the public key in the APT and YUM
repositories at:

- `https://apt.agent-harbor.com/gpg-key.asc`
- `https://yum.agent-harbor.com/gpg-key.asc`

### Document the Fingerprint

The fingerprint is the trust anchor. The key file on the repository host proves
nothing by itself: whoever can replace the repository can replace the key file
beside it. Publish the fingerprint where the repository host cannot change it:
the installation page of the documentation (its source lives in this
repository) and the installers, which compare the downloaded key against it
before they trust it.

To obtain the fingerprint from your GPG key:

```bash
# Display the key with its fingerprint
gpg --list-keys --keyid-format long "Agent Harbor Signing Key"

# Or get just the fingerprint in a compact format
gpg --fingerprint --with-colons "Agent Harbor Signing Key" | grep fpr | cut -d: -f10
```

The fingerprint is the 40-character hex string shown in the output (e.g.,
`ABCD1234EFGH5678IJKL9012MNOP3456QRST7890`). Format it with spaces every 4
characters for readability in documentation:

```markdown
## GPG Key Fingerprint

Agent Harbor packages are signed with the following GPG key:

**Fingerprint:** `ABCD 1234 EFGH 5678 IJKL 9012 MNOP 3456 QRST 7890`
**Email:** security@agent-harbor.com
```

## Step 4 — Verify Signatures Locally

After a release, verify that packages are correctly signed by the published
key. Every check below uses a keyring that holds only the downloaded key, after
its fingerprint has been compared with the published one, so a signature by any
other key fails.

```bash
# The fingerprint from the installation page, without spaces
EXPECTED=49A05F0A96A838FA15CA27831E1251FF0C8CD19D
curl -fsSL https://apt.agent-harbor.com/gpg-key.asc -o gpg-key.asc
gpg --show-keys --with-colons gpg-key.asc | awk -F: '$1 == "fpr" {print $10; exit}' \
  | grep -qx "$EXPECTED" || { echo "unexpected signing key"; exit 1; }
gpg --dearmor -o agent-harbor.gpg gpg-key.asc
```

### Verify APT Repository Signature

```bash
# Verify the InRelease file (signed repository metadata) with that key only
curl -fsSL https://apt.agent-harbor.com/dists/stable/InRelease \
  | gpgv --keyring ./agent-harbor.gpg

# Verify a .deb package signature
curl -fsSL https://apt.agent-harbor.com/pool/main/a/agent-harbor/agent-harbor_1.0.0_amd64.deb -o test.deb
dpkg-sig --verify test.deb
```

### Verify YUM Repository Signature

```bash
# Verify the repomd.xml signature with the checked key only
curl -fsSL https://yum.agent-harbor.com/repodata/repomd.xml.asc -o repomd.xml.asc
curl -fsSL https://yum.agent-harbor.com/repodata/repomd.xml -o repomd.xml
gpgv --keyring ./agent-harbor.gpg repomd.xml.asc repomd.xml

# Verify an .rpm package signature
curl -fsSL https://yum.agent-harbor.com/packages/agent-harbor-1.0.0.x86_64.rpm -o test.rpm
rpm -K test.rpm
```

### Test Installation in Containers

Each recipe compares the key's fingerprint before trusting it, and the client
configuration checks the signed repository metadata. Run each one a
second time against a repository signed by a different key, and once with a
tampered package: both must fail.

```bash
# Test APT installation
docker run --rm -it -e EXPECTED=49A05F0A96A838FA15CA27831E1251FF0C8CD19D ubuntu:24.04 bash -c '
  set -e
  apt-get update && apt-get install -y curl gpg
  curl -fsSL https://apt.agent-harbor.com/gpg-key.asc -o /tmp/gpg-key.asc
  gpg --show-keys --with-colons /tmp/gpg-key.asc | awk -F: "\$1 == \"fpr\" {print \$10; exit}" | grep -qx "$EXPECTED"
  gpg --dearmor -o /etc/apt/keyrings/agent-harbor.gpg /tmp/gpg-key.asc
  echo "deb [signed-by=/etc/apt/keyrings/agent-harbor.gpg] https://apt.agent-harbor.com stable main" \
    > /etc/apt/sources.list.d/agent-harbor.list
  apt-get update
  apt-get install -y agent-harbor
  ah --version
'

# Test YUM installation (the served .repo file sets repo_gpgcheck=1)
docker run --rm -it -e EXPECTED=49A05F0A96A838FA15CA27831E1251FF0C8CD19D fedora:40 bash -c '
  set -e
  curl -fsSL https://yum.agent-harbor.com/gpg-key.asc -o /tmp/gpg-key.asc
  gpg --show-keys --with-colons /tmp/gpg-key.asc | awk -F: "\$1 == \"fpr\" {print \$10; exit}" | grep -qx "$EXPECTED"
  rpm --import /tmp/gpg-key.asc
  curl -fsSL https://yum.agent-harbor.com/agent-harbor.repo -o /etc/yum.repos.d/agent-harbor.repo
  dnf install -y agent-harbor
  ah --version
'
```

## How the CI Pipeline Uses the Key

The release workflow (`.github/workflows/release.yml`) imports and uses the
GPG key as follows:

```yaml
# Excerpt from release.yml
build-and-upload-repos:
  runs-on: [self-hosted, nixos, x86-64-v3]
  steps:
    - name: Import GPG signing key
      env:
        GPG_SIGNING_KEY: ${{ secrets.GPG_SIGNING_KEY }}
        GPG_PASSPHRASE: ${{ secrets.GPG_PASSPHRASE }}
      run: |
        # Decode and import the private key
        echo "$GPG_SIGNING_KEY" | base64 -d | gpg --batch --import

        # Configure gpg-agent for non-interactive signing
        echo "allow-preset-passphrase" >> ~/.gnupg/gpg-agent.conf
        gpgconf --kill gpg-agent
        gpgconf --launch gpg-agent

        # Cache the passphrase for this session
        echo "$GPG_PASSPHRASE" | /usr/lib/gnupg/gpg-preset-passphrase \
          --preset $(gpg --list-secret-keys --with-keygrip | grep Keygrip | head -1 | awk '{print $3}')

    - name: Build APT repository
      env:
        GPG_KEY_ID: ${{ secrets.GPG_KEY_ID }}
      run: just build-apt-repo

    - name: Build YUM repository
      env:
        GPG_KEY_ID: ${{ secrets.GPG_KEY_ID }}
      run: just build-yum-repo
```

## Key Rotation

An installed APT client trusts exactly the keys in its local `signed-by`
keyring (`/etc/apt/keyrings/agent-harbor.gpg`), which the installer wrote once.
Changing `gpg-key.asc` on the repository host does not change that keyring, and
`scripts/build-apt-repo.sh` regenerates `gpg-key.asc` from the signing key on
every build. A rotation is therefore a change of what clients trust, and it
differs by whether the old key can still be trusted.

### Planned Rotation

For expiry or a periodic rotation (for example every 2 years), while the old
key is still sound:

1. **Generate the new key** following Step 1 and publish its fingerprint
   (Step 3) next to the current one.
2. **Sign with both keys.** Releases sign the repository metadata with the old
   and the new key, and `gpg-key.asc` carries both public keys. A client that
   trusts either key accepts the release.
3. **Bring every installed client to trust the new key** while releases are
   still signed by the old one, over the channel the old key already
   authenticates.
4. **Sign with the new key only** once that has had time to reach installed
   clients, and drop the old key from `gpg-key.asc` and the published
   fingerprints.

### Compromise

When the private key may be known to anyone else, nothing signed by it can be
trusted, including a new key delivered through the repository:

1. **Stop publishing.** Pause the release workflow and remove the key from
   GitHub Secrets.
2. **Revoke the key.** Publish its revocation certificate and remove its
   fingerprint from the documentation and the installers.
3. **Generate a new key** following Step 1, publish its fingerprint (Step 3),
   and re-sign the current repository metadata and packages with it alone. No
   overlap period: the old key is never used again.
4. **Tell users to re-bootstrap**: re-run the installer, or repeat the
   fingerprint comparison of Step 4 and replace
   `/etc/apt/keyrings/agent-harbor.gpg` and the imported RPM key by hand.
   Installed clients keep refusing new releases until they do, which is
   intended.

## Troubleshooting

### "GPG key not found" in CI

**Problem:** The workflow fails with "gpg: decryption failed: No secret key"

**Solution:** Verify the secret is correctly base64-encoded:

```bash
# Test decode (should show BEGIN PGP PRIVATE KEY BLOCK)
echo "$GPG_SIGNING_KEY" | base64 -d | head -1
```

If the decode fails, re-export the key with `-w0` to avoid line wrapping:

```bash
base64 -w0 agent-harbor-signing-key.asc > gpg-key-base64.txt
```

### "Bad passphrase" during signing

**Problem:** GPG reports "gpg: signing failed: Bad passphrase"

**Solutions:**

1. Verify the passphrase in GitHub Secrets matches what was used during key generation
2. Check for special characters that might need escaping
3. Ensure `GPG_TTY` is set in the workflow:
   ```yaml
   env:
     GPG_TTY: $(tty)
   ```

### "No pinentry" error

**Problem:** GPG prompts for passphrase interactively in CI

**Solution:** Configure GPG for non-interactive use:

```bash
# In the workflow
export GPG_TTY=$(tty)
echo "pinentry-mode loopback" >> ~/.gnupg/gpg.conf
```

### Key ID mismatch

**Problem:** Signing fails with "secret key not available"

**Solution:** Verify the `GPG_KEY_ID` matches the imported key:

```bash
# After importing, list available keys
gpg --list-secret-keys --keyid-format long

# The fingerprint should match GPG_KEY_ID
```

### Package signature verification fails

**Problem:** `dpkg-sig --verify` or `rpm -K` reports invalid signature

**Solutions:**

1. Verify the public key matches the private key used for signing
2. Check that the package wasn't modified after signing
3. Ensure the verification keyring holds the published key: repeat the
   fingerprint comparison at the start of Step 4. Never import a key you have
   not compared, and never verify against your default keyring, which may hold
   other keys.

## References

- [GnuPG Documentation](https://gnupg.org/documentation/)
- [Debian Policy — Package Signing](https://wiki.debian.org/SecureApt)
- [RPM GPG Key Signing](https://rpm-software-management.github.io/rpm/manual/signatures.html)
- [GitHub Encrypted Secrets](https://docs.github.com/en/actions/security-guides/encrypted-secrets)
- [reprepro — Signing Repositories](https://wiki.debian.org/DebianRepository/SetupWithReprepro)
- [Cloudflare R2 Setup](how-to-set-up-cloudflare-repositories.md) — Related guide for hosting repositories
