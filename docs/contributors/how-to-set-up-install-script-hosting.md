# How to Set Up Install Script Hosting

This guide explains how to host the Agent Harbor install script at
`install.agent-harbor.com` using Cloudflare Pages. The install script provides
a one-liner for users to install Agent Harbor on Linux and macOS.

**Audience:** Team admins and release engineers setting up the CI/CD pipeline.
For general release workflow information, see the
[Release Checklist](../Release-Checklist.md).

## Overview

The install script (`scripts/install.sh`) is a shell script that:

1. Detects the user's operating system and distribution
2. Adds the appropriate package repository (APT or YUM)
3. Installs the GPG signing key
4. Installs Agent Harbor via the native package manager

```
 User Installation Flow
┌─────────────────────────────────────────────────────────────────────────────┐
│                                                                             │
│   curl -fsSL https://install.agent-harbor.com | sh                            │
│                         │                                                   │
│                         ▼                                                   │
│   ┌─────────────────────────────────────────────────────────────────────┐   │
│   │                    Cloudflare Pages                                 │   │
│   │                 (install-agent-harbor-com)                            │   │
│   │                         │                                           │   │
│   │                         ▼                                           │   │
│   │                  scripts/install.sh                                 │   │
│   └─────────────────────────────────────────────────────────────────────┘   │
│                         │                                                   │
│                         ▼                                                   │
│   ┌────────────────────────────────────────────────────────────────────┐    │
│   │  Script detects OS:                                                │    │
│   │  • Debian/Ubuntu → apt.agent-harbor.com → apt install              │    │
│   │  • RHEL/Fedora   → yum.agent-harbor.com → dnf install              │    │
│   │  • macOS         → brew install (via tap)                          │    │
│   └────────────────────────────────────────────────────────────────────┘    │
│                                                                             │
└─────────────────────────────────────────────────────────────────────────────┘
```

**URL:** `https://install.agent-harbor.com`

**Usage:**

```bash
# Standard installation (interactive - prompts before system changes)
curl -fsSL https://install.agent-harbor.com | sh

# Skip confirmation prompts (for automation/CI)
curl -fsSL https://install.agent-harbor.com | sh -s -- --yes

# Show help
curl -fsSL https://install.agent-harbor.com | sh -s -- --help
```

## Prerequisites

| Requirement                    | Notes                                        |
| ------------------------------ | -------------------------------------------- |
| Cloudflare account             | Free tier is sufficient                      |
| Domain managed by Cloudflare   | For custom domain `install.agent-harbor.com` |
| GitHub repository admin access | For managing secrets (if using CI deploy)    |

## Step 1 — Create Cloudflare Pages Project

### Create the Project

1. Log in to [Cloudflare Dashboard](https://dash.cloudflare.com)
2. Navigate to **Workers & Pages** > **Pages**
3. Click **Create application** > **Pages** > **Direct Upload**
4. Enter project name: `install-agent-harbor-com`
5. Click **Create project**

### Prepare the Deployment Files

The install script needs to be served as plain text with the correct headers.

```bash
# Create a deployment directory
mkdir -p deploy-install-script

# Copy the install script as the index file
# Cloudflare Pages serves index.html at the root path
cp scripts/install.sh deploy-install-script/index.html

# Create _headers file to set Content-Type
cat > deploy-install-script/_headers << 'EOF'
/*
  Content-Type: text/plain; charset=utf-8
  X-Content-Type-Options: nosniff
EOF
```

### Upload to Cloudflare Pages

1. Go to your Pages project (`install-agent-harbor-com`)
2. Click **Upload assets**
3. Upload the contents of `deploy-install-script/`:
   - `index.html` (the install script)
   - `_headers` (content-type configuration)
4. Click **Deploy site**

## Step 2 — Configure Custom Domain

### Add the Domain

1. In your Pages project, go to **Custom domains** tab
2. Click **Set up a custom domain**
3. Enter: `install.agent-harbor.com`
4. Click **Continue**

### DNS Configuration

If your domain (`agent-harbor.com`) is managed by Cloudflare:

- Cloudflare automatically creates the required CNAME record
- Click **Activate domain**

If using external DNS, add this CNAME record:

```
install.agent-harbor.com  CNAME  install-agent-harbor-com.pages.dev
```

Then click **Check DNS** in Cloudflare and **Activate domain** once verified.

### Wait for TLS Certificate

Cloudflare automatically provisions a TLS certificate. This typically takes
1-5 minutes but can take up to 15 minutes.

## Step 3 — Verify the Deployment

### Test Basic Download

```bash
# Download the script and check the first few lines
curl -fsSL https://install.agent-harbor.com | head -20
```

Expected output should show the script shebang and header comments:

```bash
#!/bin/sh
# Agent Harbor Install Script
# https://github.com/blocksense-network/agent-harbor
...
```

### Test Content-Type Header

```bash
curl -I https://install.agent-harbor.com 2>&1 | grep -i content-type
```

Expected: `content-type: text/plain; charset=utf-8`

### Test Non-Interactive Mode

```bash
# Non-interactive (piped) mode defaults to accepting changes
curl -fsSL https://install.agent-harbor.com | sh
```

This should proceed with installation (if not already installed) since piped mode defaults to "yes" for confirmations.

### Test Help Output

```bash
curl -fsSL https://install.agent-harbor.com | sh -s -- --help
```

## Step 4 — Set Up Automated Deployment (Optional)

For automatic updates when the install script changes, configure CI/CD deployment.

### Create Cloudflare API Token

1. Go to [Cloudflare API Tokens](https://dash.cloudflare.com/profile/api-tokens)
2. Click **Create Token**
3. Use the **Edit Cloudflare Workers** template or create custom:
   - **Permissions:** Account > Cloudflare Pages > Edit
   - **Zone Resources:** Include your zone
4. Click **Continue to summary** > **Create Token**
5. Copy the token (shown only once)

### Add GitHub Secrets

Add these secrets to your repository:

| Secret                  | Value                      |
| ----------------------- | -------------------------- |
| `CLOUDFLARE_API_TOKEN`  | API token from above       |
| `CLOUDFLARE_ACCOUNT_ID` | Your Cloudflare account ID |

### Add Workflow Job

Add this job to `.github/workflows/release.yml`:

```yaml
deploy-install-script:
  name: Deploy install script to Cloudflare Pages
  runs-on: ubuntu-latest
  needs: [verify-linux-packages] # Only deploy after packages are verified

  steps:
    - uses: actions/checkout@v5

    - name: Prepare deployment
      run: |
        mkdir -p deploy
        cp scripts/install.sh deploy/index.html
        cat > deploy/_headers << 'EOF'
        /*
          Content-Type: text/plain; charset=utf-8
          X-Content-Type-Options: nosniff
        EOF

    - name: Deploy to Cloudflare Pages
      uses: cloudflare/pages-action@v1
      with:
        apiToken: ${{ secrets.CLOUDFLARE_API_TOKEN }}
        accountId: ${{ secrets.CLOUDFLARE_ACCOUNT_ID }}
        projectName: install-agent-harbor-com
        directory: deploy
```

## Alternative: Cloudflare R2 Hosting

If you prefer to use R2 (consistent with package repositories), you can host
the install script there instead of Pages.

### Create R2 Bucket

1. Go to **R2** > **Create bucket**
2. Name: `install-agent-harbor-com`
3. Enable public access in Settings
4. Add custom domain: `install.agent-harbor.com`

### Upload Script

```bash
# Configure rclone (if not already done)
export CLOUDFLARE_ACCOUNT_ID="your-account-id"
export CLOUDFLARE_R2_ACCESS_KEY="your-access-key"
export CLOUDFLARE_R2_SECRET_KEY="your-secret-key"

# Upload with correct content-type
rclone copyto scripts/install.sh r2:install-agent-harbor-com/index.html \
  --header-upload "Content-Type: text/plain; charset=utf-8"
```

> **Note:** R2 doesn't support `_headers` files, so you need to set headers
> via the API or use Cloudflare Transform Rules.

## Updating the Install Script

### Manual Update

1. Edit `scripts/install.sh` in the repository
2. Prepare deployment files:
   ```bash
   mkdir -p deploy-install-script
   cp scripts/install.sh deploy-install-script/index.html
   ```
3. Upload via Cloudflare Pages dashboard

### Automated Update (with CI)

1. Edit `scripts/install.sh`
2. Commit and push to `main` branch (or create a release tag)
3. CI workflow automatically deploys to Cloudflare Pages

## Troubleshooting

### Script Downloads as HTML

**Problem:** `curl` receives HTML instead of the shell script

**Cause:** Missing or incorrect `Content-Type` header

**Solution:** Verify `_headers` file is deployed:

```bash
# Check actual content-type
curl -I https://install.agent-harbor.com
```

If showing `text/html`, redeploy with the `_headers` file.

### "Syntax error" When Running Script

**Problem:** Script fails with syntax errors

**Cause:** Script is being served with HTML wrapper or wrong encoding

**Solution:**

1. Verify raw script is served: `curl https://install.agent-harbor.com | head -1`
   - Should show `#!/bin/sh`, not `<!DOCTYPE html>`
2. Ensure `index.html` contains only the script, no HTML wrapper
3. Verify UTF-8 encoding without BOM

### Custom Domain Not Resolving

**Problem:** DNS lookup fails for `install.agent-harbor.com`

**Solutions:**

1. Wait for DNS propagation (up to 48 hours, usually minutes)
2. Verify CNAME record exists:
   ```bash
   dig install.agent-harbor.com CNAME
   ```
3. Check for conflicting A/AAAA records

### TLS Certificate Errors

**Problem:** Browser or curl shows certificate errors

**Solutions:**

1. Wait up to 15 minutes for automatic certificate provisioning
2. Check certificate status in Pages dashboard > Custom domains
3. Verify domain is "Active" not "Pending"

### Cloudflare Pages Deployment Failed

**Problem:** CI deployment fails with "Project not found"

**Solutions:**

1. Verify project name matches exactly: `install-agent-harbor-com`
2. Check API token has Pages edit permission
3. Verify account ID is correct

## Security Considerations

### Script Integrity

Users piping to shell should verify:

1. The URL uses HTTPS (enforced by Cloudflare)
2. The domain is correct (`install.agent-harbor.com`)
3. The script shows confirmation prompts before making system changes

### Alternative Installation

For security-conscious users who prefer not to pipe to shell:

```bash
# Download and inspect first
curl -fsSL https://install.agent-harbor.com -o install.sh
less install.sh  # Review the script
sh install.sh
```

Document this option in user-facing documentation.

### Script Best Practices

The install script should:

- Exit on any error (`set -e`)
- Use secure defaults
- Validate inputs
- Show confirmation prompts before system changes
- Display exact commands that will run
- Support `--yes` for automation
- Log actions clearly
- Handle interrupts gracefully

## References

- [Cloudflare Pages Documentation](https://developers.cloudflare.com/pages/)
- [Pages Direct Upload](https://developers.cloudflare.com/pages/get-started/direct-upload/)
- [Pages Custom Domains](https://developers.cloudflare.com/pages/configuration/custom-domains/)
- [Pages Headers Configuration](https://developers.cloudflare.com/pages/configuration/headers/)
- [Cloudflare Pages GitHub Action](https://github.com/cloudflare/pages-action)
- [Cloudflare R2 Repositories](how-to-set-up-cloudflare-repositories.md) — Related guide for APT/YUM hosting
- [Linux Repository Setup](../Linux-Repository-Setup.md) — User-facing repository documentation
