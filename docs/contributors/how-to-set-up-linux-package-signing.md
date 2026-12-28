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

`packaging/keys/` holds the trusted public keys, one file per key, named by its
fingerprint. The repositories, the `agent-harbor-archive-keyring` package and the
install script all take them from there.

```bash
# Export the public key into the repository; GPG_KEY_ID is the fingerprint
gpg --armor --export "$GPG_KEY_ID" > "packaging/keys/$GPG_KEY_ID.asc"

# Verify the public key
gpg --show-keys "packaging/keys/$GPG_KEY_ID.asc"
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

The release workflow serves the keys of `packaging/keys/` at the root of the APT
and YUM repositories, as a binary keyring and armoured:

- `agent-harbor-archive-keyring.pgp`
- `agent-harbor-archive-keyring.asc`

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
# In a checkout of the release: its trusted keys, which the installation page shows
EXPECTED=$(python3 scripts/archive_keyring.py fingerprints packaging/keys)
curl -fsSL https://apt.agent-harbor.com/agent-harbor-archive-keyring.pgp -o agent-harbor.pgp
[ "$(python3 scripts/archive_keyring.py keyring-fingerprints agent-harbor.pgp)" = "$EXPECTED" ] \
  || { echo "unexpected signing key"; exit 1; }
```

### Verify APT Repository Signature

```bash
# Verify the InRelease file (signed repository metadata) with that key only
curl -fsSL https://apt.agent-harbor.com/dists/stable/InRelease \
  | gpgv --keyring ./agent-harbor.pgp

# Verify a .deb package signature
curl -fsSL https://apt.agent-harbor.com/pool/main/a/agent-harbor/agent-harbor_1.0.0_amd64.deb -o test.deb
dpkg-sig --verify test.deb
```

### Verify YUM Repository Signature

```bash
# Verify the repomd.xml signature with the checked key only
curl -fsSL https://yum.agent-harbor.com/repodata/repomd.xml.asc -o repomd.xml.asc
curl -fsSL https://yum.agent-harbor.com/repodata/repomd.xml -o repomd.xml
gpgv --keyring ./agent-harbor.pgp repomd.xml.asc repomd.xml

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
docker run --rm -it -e EXPECTED="$EXPECTED" ubuntu:24.04 bash -c '
  set -e
  apt-get update && apt-get install -y curl gpg
  curl -fsSL https://apt.agent-harbor.com/agent-harbor-archive-keyring.pgp -o /usr/share/keyrings/agent-harbor-archive-keyring.pgp
  [ "$(gpg --show-keys --with-colons /usr/share/keyrings/agent-harbor-archive-keyring.pgp | awk -F: "/^pub/ {p = 1} p && /^fpr/ {print \$10; p = 0}" | sort)" = "$EXPECTED" ]
  echo "deb [signed-by=/usr/share/keyrings/agent-harbor-archive-keyring.pgp] https://apt.agent-harbor.com stable main" \
    > /etc/apt/sources.list.d/agent-harbor.list
  apt-get update
  apt-get install -y agent-harbor-archive-keyring agent-harbor
  ah --version
'

# Test YUM installation (the served .repo file sets repo_gpgcheck=1 and gpgcheck=1)
docker run --rm -it -e EXPECTED="$EXPECTED" fedora:40 bash -c '
  set -e
  curl -fsSL https://yum.agent-harbor.com/agent-harbor-archive-keyring.asc -o /etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor
  [ "$(gpg --show-keys --with-colons /etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor | awk -F: "/^pub/ {p = 1} p && /^fpr/ {print \$10; p = 0}" | sort)" = "$EXPECTED" ]
  curl -fsSL https://yum.agent-harbor.com/agent-harbor.repo -o /etc/yum.repos.d/agent-harbor.repo
  dnf install -y agent-harbor-archive-keyring agent-harbor
  ah --version
'
```

## How the CI Pipeline Uses the Key

The `build-and-upload-repos` job of the release workflow
(`.github/workflows/release.yml`) uses the key; read its steps there rather
than a copy here. Its "Sign the APT and YUM repositories" step runs
`scripts/build-signed-linux-repos.sh`, which imports `GPG_SIGNING_KEY` into a
GnuPG home of its own, checks that it is the key `GPG_KEY_ID` and
`packaging/keys/` name, signs both repositories, and removes the key again,
also on failure. The next step removes it if the script was killed.

A dry run runs the same step with the same secrets in its
`verify-linux-repo-signing` job and uploads nothing. Run one after you change
the `GPG_*` secrets: when they hold another key, the job fails and names the
expected and the found fingerprint.

## Key Rotation

An installed APT client trusts exactly the keys in its local `signed-by`
keyring (`/usr/share/keyrings/agent-harbor-archive-keyring.pgp`), which the
`agent-harbor-archive-keyring` package owns. Changing the served keyring does not
change that file; an upgrade of the package does. Both are built from
`packaging/keys/`. A rotation is therefore a change of what clients trust, and it
differs by whether the old key can still be trusted.

### Planned Rotation

For expiry or a periodic rotation (for example every 2 years), while the old
key is still sound:

1. **Generate the new key** following Step 1.
2. **Ship both keys.** In one release, `packaging/keys/` gains the new key and
   the installation page shows both fingerprints. The old key still signs. An
   upgrade brings the keyring package with both keys to each host, over the
   channel the old key already authenticates.
3. **Sign the metadata with both keys.** From the next release and for at least
   60 days, both keys sign the repository metadata. Each `.rpm` keeps one
   signature.
4. **Sign with the new key only.** After that, the old key leaves
   `packaging/keys/` and the installation page.

[Packaging.md](../../specs/Packaging.md), "A later rotation", is the rule.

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
4. **Tell users to replace the key by hand.** The installer does not rewrite a
   key file that the keyring package owns, so running it again is not enough.
   Download the new keyring, compare its fingerprint with the installation page,
   and put it in the place of the old one:
   - Debian / Ubuntu: `/usr/share/keyrings/agent-harbor-archive-keyring.pgp`.
   - Fedora / RHEL: `/etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor`. DNF also keeps
     its own copies of the old key: find it with `rpm -qi gpg-pubkey`, remove it
     with `sudo rpm -e gpg-pubkey-<version>-<release>`, and delete the
     repository's cache, `/var/cache/dnf/agent-harbor-*` or
     `/var/cache/libdnf5/agent-harbor-*`.

   Installed clients keep refusing new releases until then, which is intended.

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
