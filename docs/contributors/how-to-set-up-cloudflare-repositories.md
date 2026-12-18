# How to Set Up Cloudflare R2 Repositories

This guide explains how to configure Cloudflare R2 buckets for hosting Linux
package repositories (APT, YUM, Alpine APK, and Arch Linux). Once configured,
users can install Agent Harbor using their distribution's package manager with
automatic updates.

**Audience:** Team admins and release engineers setting up the CI/CD pipeline.
For general release workflow information, see the
[Release Checklist](../Release-Checklist.md).

## Overview

Agent Harbor uses Cloudflare R2 (S3-compatible object storage) to host Linux
package repositories. R2 provides:

- Global CDN distribution with low latency
- No egress fees (unlike AWS S3)
- Easy custom domain configuration
- Public access without authentication for users

```
 Repository Infrastructure
┌──────────────────────────────────────────────────────────────────────────────────┐
│                                                                                  │
│   GitHub Actions                                                                 │
│   ┌──────────────────────────────────────────────────────────────────────────┐   │
│   │ build-linux → build-apt-repo → build-yum-repo → build-alpine-repo       │   │
│   │   (Nix)        (reprepro)       (createrepo_c)    (apk-tools)           │   │
│   │             → build-arch-repo → generate-index → upload-to-r2           │   │
│   │               (repo-add)        (HTML pages)      (rclone)              │   │
│   └──────────────────────────────────────────────────────────────────────────┘   │
│                                         │                                        │
│                                         ▼                                        │
│            ┌────────────────────────────────────────────────────────┐            │
│            │                   Cloudflare R2                        │            │
│            │  ┌────────────┐ ┌────────────┐ ┌────────────┐ ┌─────────────┐     │
│            │  │apt-agent-  │ │yum-agent-  │ │apk-agent-  │ │arch-agent-  │     │
│            │  │  harbor    │ │  harbor    │ │  harbor    │ │  harbor     │     │
│            │  └─────┬──────┘ └─────┬──────┘ └─────┬──────┘ └──────┬──────┘     │
│            └────────┼──────────────┼──────────────┼───────────────┼──────┘      │
│                     │              │              │               │              │
└─────────────────────┼──────────────┼──────────────┼───────────────┼──────────────┘
                      ▼              ▼              ▼               ▼
          apt.agent-harbor.com  yum.agent-harbor.com  apk.agent-harbor.com  arch.agent-harbor.com
                      │              │              │               │
                      ▼              ▼              ▼               ▼
                ┌──────────────────────────────────────────────────────┐
                │                    End Users                         │
                │  apt install agent-harbor    apk add agent-harbor   │
                │  dnf install agent-harbor    pacman -S agent-harbor  │
                └──────────────────────────────────────────────────────┘
```

## Prerequisites

| Requirement                    | Notes                           |
| ------------------------------ | ------------------------------- |
| Cloudflare account             | Free tier is sufficient         |
| Domain managed by Cloudflare   | For custom domain configuration |
| GitHub repository admin access | For managing repository secrets |

## Step 1 — Create R2 Buckets

### Log in to Cloudflare Dashboard

1. Go to [Cloudflare Dashboard](https://dash.cloudflare.com)
2. Select your account

### Create the APT Repository Bucket

1. Navigate to **R2** in the sidebar
2. Click **Create bucket**
3. Configure the bucket:
   - **Bucket name:** `apt-agent-harbor`
   - **Location:** Automatic (or choose a specific region)
4. Click **Create bucket**

### Create the YUM Repository Bucket

Repeat the above steps with:

- **Bucket name:** `yum-agent-harbor`

### Create the Alpine APK Repository Bucket

Repeat with:

- **Bucket name:** `apk-agent-harbor`

### Create the Arch Linux Repository Bucket

Repeat with:

- **Bucket name:** `arch-agent-harbor`

### Create the Downloads Bucket (portable tarballs)

Repeat with:

- **Bucket name:** `downloads-agent-harbor`

> This bucket hosts the **portable Linux tarballs** uploaded by
> `release.yml`'s "Upload Linux portable tarballs to Cloudflare R2" step
> (`scripts/upload-linux-portable-cloudflare.sh`, served at
> `downloads.agent-harbor.com/linux/...`). It is **not** a package repository, but
> the release pipeline expects it to exist and be writable by the R2 token below —
> omitting it makes that step fail with `S3 403 Forbidden`.

## Step 2 — Enable Public Access

For each bucket, enable public access so users can download packages without
authentication.

### Configure apt-agent-harbor Bucket

1. Go to **R2** > **apt-agent-harbor**
2. Click **Settings** tab
3. Under **Public access**, click **Allow Access**
4. Confirm the action

### Configure yum-agent-harbor Bucket

Repeat for the `yum-agent-harbor` bucket.

### Configure apk-agent-harbor and arch-agent-harbor Buckets

Repeat for the `apk-agent-harbor` and `arch-agent-harbor` buckets.

### Configure downloads-agent-harbor Bucket

Repeat for the `downloads-agent-harbor` bucket (portable tarballs are public downloads).

> **Note:** Public access means anyone can read files, but only authenticated
> API calls can write. This is the correct configuration for package repositories.

## Step 3 — Configure Custom Domains

Custom domains provide user-friendly URLs and automatic TLS certificates.

### Add Domain to APT Bucket

1. Go to **R2** > **apt-agent-harbor** > **Settings**
2. Under **Custom Domains**, click **Connect Domain**
3. Enter: `apt.agent-harbor.com`
4. Click **Continue**
5. If your domain is on Cloudflare DNS:
   - Cloudflare automatically adds the required DNS records
   - Click **Activate**
6. If using external DNS:
   - Add the CNAME record shown
   - Wait for DNS propagation
   - Click **Activate**

### Add Domain to YUM Bucket

Repeat for `yum.agent-harbor.com` on the `yum-agent-harbor` bucket.

### Add Domain to Alpine APK Bucket

Repeat for `apk.agent-harbor.com` on the `apk-agent-harbor` bucket.

### Add Domain to Arch Linux Bucket

Repeat for `arch.agent-harbor.com` on the `arch-agent-harbor` bucket.

### Add Domain to Downloads Bucket

Repeat for `downloads.agent-harbor.com` on the `downloads-agent-harbor` bucket.

### Manual DNS Configuration

If not using Cloudflare DNS, add these CNAME records:

```
apt.agent-harbor.com        CNAME  pub-<account-id>.r2.dev
yum.agent-harbor.com        CNAME  pub-<account-id>.r2.dev
apk.agent-harbor.com        CNAME  pub-<account-id>.r2.dev
arch.agent-harbor.com       CNAME  pub-<account-id>.r2.dev
downloads.agent-harbor.com  CNAME  pub-<account-id>.r2.dev
```

The exact R2 public hostname is shown in the bucket settings under **Public URL**.

## Step 4 — Create R2 API Credentials

The CI/CD pipeline needs API credentials to upload files to R2.

### Create API Token

1. Go to **R2** in the sidebar
2. Click **Manage R2 API Tokens** (upper right)
3. Click **Create API Token**
4. Configure the token:
   - **Token name:** `agent-harbor-release-pipeline`
   - **Permissions:** Object Read & Write
   - **Specify bucket(s):** Select all five: `apt-agent-harbor`, `yum-agent-harbor`, `apk-agent-harbor`, `arch-agent-harbor`, and `downloads-agent-harbor` (the last one is required for the portable-tarball upload step; omitting it causes `S3 403 Forbidden`)
   - **TTL:** No expiration (or set a reminder to rotate)
5. Click **Create API Token**
6. **Copy both credentials immediately** (shown only once):
   - Access Key ID
   - Secret Access Key

### Get Account ID

The account ID is in your Cloudflare Dashboard URL:

```
https://dash.cloudflare.com/<account-id>/...
                            ^^^^^^^^^^^^
                            This is your account ID
```

Or find it in **R2** > **Overview** page.

## Step 5 — Configure GitHub Secrets

Add these secrets to your GitHub repository (Settings > Secrets and variables >
Actions):

| Secret                  | Value                    | How to Obtain                |
| ----------------------- | ------------------------ | ---------------------------- |
| `CLOUDFLARE_ACCOUNT_ID` | 32-character account ID  | Dashboard URL or R2 Overview |
| `R2_ACCESS_KEY_ID`      | R2 API Access Key ID     | From Step 4 token creation   |
| `R2_SECRET_ACCESS_KEY`  | R2 API Secret Access Key | From Step 4 token creation   |

### Adding Secrets via GitHub CLI

```bash
gh secret set CLOUDFLARE_ACCOUNT_ID --body "your-32-char-account-id"
gh secret set R2_ACCESS_KEY_ID --body "your-access-key-id"
gh secret set R2_SECRET_ACCESS_KEY --body "your-secret-access-key"
```

## Step 6 — Verify the Setup

### Test Bucket Access

After uploading content (either manually or via CI), verify public access:

```bash
# Test APT repository
curl -I https://apt.agent-harbor.com/gpg-key.asc
# Should return: HTTP/2 200

# Test YUM repository
curl -I https://yum.agent-harbor.com/repodata/repomd.xml
# Should return: HTTP/2 200

# Test Alpine APK repository (keys/<keyname>.rsa.pub, a key of packaging/keys/apk/)
curl -I https://apk.agent-harbor.com/keys/<keyname>.rsa.pub
# Should return: HTTP/2 200

# Test Arch Linux repository
curl -I https://arch.agent-harbor.com/agent-harbor-archive-keyring.asc
# Should return: HTTP/2 200

# Test portable-tarball downloads (after a release has run)
curl -I https://downloads.agent-harbor.com/linux/latest/agent-harbor-portable-latest-x86_64-linux.tar.gz
# Should return: HTTP/2 200
```

An HTTP 200 shows only that the bucket serves the file. Verify that it is the release's,
with the release key imported (`curl -fsSL https://apt.agent-harbor.com/gpg-key.asc | gpg --import`):

```bash
base=https://downloads.agent-harbor.com/linux
curl -fsSLO "$base/latest/SHA256SUMS" -O "$base/latest/SHA256SUMS.asc"
gpg --verify SHA256SUMS.asc SHA256SUMS
name="$(awk '/x86_64-linux/ {print $2}' SHA256SUMS)"   # names the versioned file
ver="${name#agent-harbor-portable-}"; ver="${ver%-x86_64-linux.tar.gz}"
curl -fsSLO "$base/v$ver/$name"
sha256sum --check --ignore-missing SHA256SUMS
```

These requests show that each bucket serves its content. That the content is right is shown by
installing from it: the release workflow's `verify-apt-repo.sh`, `verify-yum-repo.sh`,
`verify-arch-repo.sh` and `verify-alpine-repo.sh` steps install from each built repository in a
clean container.

### Test DNS Resolution

```bash
# Verify DNS records
dig apt.agent-harbor.com
dig yum.agent-harbor.com
dig apk.agent-harbor.com
dig arch.agent-harbor.com

# All should resolve to Cloudflare IPs
```

### Test TLS Certificates

```bash
# Verify TLS is working
curl -vI https://apt.agent-harbor.com 2>&1 | grep -A5 "Server certificate"
```

## Manual Upload for Testing

Before the first release, you can manually upload test content to verify the
setup works.

### Upload Using rclone

```bash
# Configure rclone for R2
cat >> ~/.config/rclone/rclone.conf << EOF
[r2]
type = s3
provider = Cloudflare
access_key_id = YOUR_ACCESS_KEY
secret_access_key = YOUR_SECRET_KEY
endpoint = https://YOUR_ACCOUNT_ID.r2.cloudflarestorage.com
acl = private
EOF

# Test upload
echo "Test file" > test.txt
rclone copy test.txt r2:apt-agent-harbor/

# Verify
curl https://apt.agent-harbor.com/test.txt

# Clean up
rclone delete r2:apt-agent-harbor/test.txt
```

### Upload Using AWS CLI

R2 is S3-compatible, so AWS CLI works:

```bash
# Configure AWS CLI for R2
export AWS_ACCESS_KEY_ID="your-access-key"
export AWS_SECRET_ACCESS_KEY="your-secret-key"
export AWS_ENDPOINT_URL="https://YOUR_ACCOUNT_ID.r2.cloudflarestorage.com"

# Test upload
aws s3 cp test.txt s3://apt-agent-harbor/

# List bucket contents
aws s3 ls s3://apt-agent-harbor/
```

## How the CI Pipeline Uses R2

The release workflow uploads repositories using the `scripts/upload-repo-cloudflare.sh`
script, which supports all four repository types:

```yaml
# Excerpt from .github/workflows/release.yml
- name: Upload repositories to Cloudflare R2
  env:
    CLOUDFLARE_ACCOUNT_ID: ${{ secrets.CLOUDFLARE_ACCOUNT_ID }}
    R2_ACCESS_KEY_ID: ${{ secrets.R2_ACCESS_KEY_ID }}
    R2_SECRET_ACCESS_KEY: ${{ secrets.R2_SECRET_ACCESS_KEY }}
  run: |
    ./scripts/upload-repo-cloudflare.sh \
      --apt-repo dist/apt-repo \
      --yum-repo dist/yum-repo \
      --apk-repo dist/apk-repo \
      --arch-repo dist/arch-repo
```

The upload script configures rclone and publishes each repository to its
corresponding R2 bucket (`apt-agent-harbor`, `yum-agent-harbor`, `apk-agent-harbor`,
`arch-agent-harbor`). Each repository domain also serves an auto-generated
`index.html` landing page with setup instructions for end users.

A publication is consistent at every moment a client can observe it:

1. **Packages first.** New package files and unsigned indexes are uploaded
   under names that never change, and each is read back and its hash checked
   before anything refers to it.
2. **Signed metadata last.** The signed metadata (`InRelease`, `Release.gpg`,
   `repomd.xml.asc` and `repomd.xml`, `APKINDEX.tar.gz`, the Arch database) is
   uploaded after every file it names is in place. Uploading it is the commit
   point of the release: before it, clients see the previous release; after
   it, the new one. A run that stops earlier leaves the previous release
   intact and is completed by running it again.
3. **Old packages outlive the metadata that names them.** A package the new
   metadata no longer lists is deleted only after a retention period (at least
   the longest metadata cache lifetime plus a day), so a client holding the
   previous metadata can still fetch what it lists.
4. **One publication at a time.** Publications to these buckets share one
   workflow concurrency group across all tags and dispatches, so two releases
   never interleave their uploads.

## Cost Considerations

Cloudflare R2 pricing (as of 2024):

| Resource    | Free Tier   | Beyond Free Tier         |
| ----------- | ----------- | ------------------------ |
| Storage     | 10 GB/month | $0.015/GB-month          |
| Class A ops | 1M/month    | $4.50/million            |
| Class B ops | 10M/month   | $0.36/million            |
| Egress      | Unlimited   | Free (no egress charges) |

Package repositories typically fall well within the free tier for small to
medium projects.

## Troubleshooting

### "AccessDenied" on Public URL

**Problem:** Users get 403 errors when accessing the repository

**Solutions:**

1. Verify public access is enabled (Step 2)
2. Check the custom domain is activated
3. Verify the object exists:
   ```bash
   # Using rclone to list bucket contents
   rclone ls r2:apt-agent-harbor/
   ```

### "SignatureDoesNotMatch" During Upload

**Problem:** CI fails with S3 signature error

**Solutions:**

1. Verify the access key and secret key are correct
2. Check for trailing whitespace in GitHub Secrets
3. Ensure the endpoint URL uses the correct account ID

### Custom Domain Not Working

**Problem:** DNS resolves but HTTPS fails

**Solutions:**

1. Wait up to 15 minutes for TLS certificate provisioning
2. Verify the custom domain is "Active" in bucket settings
3. Check for conflicting DNS records (CNAME flattening may be needed)

### "NoSuchBucket" Error

**Problem:** Upload fails with bucket not found

**Solution:** Verify bucket names match exactly (case-sensitive):

- `apt-agent-harbor` — APT/Debian packages
- `yum-agent-harbor` — YUM/RPM packages
- `apk-agent-harbor` — Alpine APK packages
- `arch-agent-harbor` — Arch Linux packages
- R2 path format: `r2:apt-agent-harbor/` (note the colon, not slash)

### Cache Issues

**Problem:** Users see stale package metadata after release

**Solution:** The upload script serves metadata with
`Cache-Control: no-store, max-age=0, must-revalidate` and purges the metadata
URLs from the Cloudflare cache after the commit point, so a client sees new
metadata on its next `apt update` or `dnf makecache`. Stale metadata is
harmless anyway: the packages it lists are retained (point 3 above). If a
client still sees old metadata, check that no Cache Rule overrides the
upload's `Cache-Control` for the metadata paths.

## Security Considerations

### Access Control

- R2 API tokens should have minimal required permissions
- Use separate tokens for read-only and write access if needed
- Rotate API tokens periodically

### Content Security

Each repository's index is signed, and the client verifies it against a key it installed first:

| Repository                                              | Signed object                                                            | Key users install                                        |
| ------------------------------------------------------- | ------------------------------------------------------------------------ | -------------------------------------------------------- |
| APT                                                     | `InRelease` / `Release.gpg`                                              | `gpg-key.asc` (release GPG key)                          |
| YUM/DNF                                                 | `repodata/repomd.xml` (`repo_gpgcheck=1`) and each `.rpm` (`gpgcheck=1`) | `gpg-key.asc` (release GPG key)                          |
| Alpine APK                                              | `APKINDEX.tar.gz` and each `.apk`                                        | `keys/<keyname>.rsa.pub` (an RSA key, not a GPG key)     |
| Arch                                                    | the repository database (`agent-harbor.db`) and each package (`.sig`)    | `agent-harbor-archive-keyring.asc`, through `pacman-key` |
| Portable tarballs (`downloads.agent-harbor.com/linux/`) | `SHA256SUMS`, by `SHA256SUMS.asc` (detached)                             | `gpg-key.asc` (release GPG key)                          |

The portable tarballs are not a repository: each release publishes `SHA256SUMS` and its
detached signature `SHA256SUMS.asc` beside them, and `latest/` carries the same two files
([Packaging.md § Linux portable tarball authentication](../../specs/Packaging.md#linux-portable-tarball-authentication)).

The GPG key and the DEB/RPM side are set up in
[Linux Package Signing](how-to-set-up-linux-package-signing.md); the Alpine RSA key and the Arch
database signature are milestone IS-M4 of
[Install Script and Nix Route](../../milestones/2026-11-19-Install-Script-and-Nix-Route.milestones.org).

### Audit Logging

Enable R2 audit logs in Cloudflare to track:

- Upload/delete operations
- API token usage
- Access patterns

## References

- [Cloudflare R2 Documentation](https://developers.cloudflare.com/r2/)
- [R2 Public Buckets](https://developers.cloudflare.com/r2/buckets/public-buckets/)
- [R2 Custom Domains](https://developers.cloudflare.com/r2/buckets/public-buckets/#custom-domains)
- [R2 API Tokens](https://developers.cloudflare.com/r2/api/s3/tokens/)
- [rclone R2 Configuration](https://rclone.org/s3/#cloudflare-r2)
- [Linux Package Signing](how-to-set-up-linux-package-signing.md) — Related guide for GPG signing
- [Install Script Hosting](how-to-set-up-install-script-hosting.md) — Related guide for install.agent-harbor.com
