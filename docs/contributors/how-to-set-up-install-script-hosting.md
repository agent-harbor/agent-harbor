# How to Set Up Install Script Hosting

This guide explains how to host the Agent Harbor install script at
`install.agent-harbor.com` using Cloudflare Pages. The install script provides
a one-liner for users to install Agent Harbor on Linux and macOS, and, at
`https://install.agent-harbor.com/windows`, a PowerShell one-liner for Windows
(`irm https://install.agent-harbor.com/windows | iex`).

**Audience:** Team admins and release engineers setting up the CI/CD pipeline.
For general release workflow information, see the
[Release Checklist](../Release-Checklist.md).

## Overview

The install script is `install/` (the dispatcher `install.sh`, the native backend and `lib/common.sh`),
bundled into one file by `scripts/bundle-install-script.sh`. `release.yml` job `generate-install-script`
deploys the bundle with each release to the Cloudflare Pages project `agent-harbor-install`
(`--branch=main`); `nix-ci.yml` deploys per-branch previews to the same project.

The Windows install script is `install/install.ps1`, a separate PowerShell script. The bundler copies
it to `install.ps1` beside `install.sh`, substituting only its provenance lines, checks that it is
ASCII and parses, and adds two rewrites to `_redirects`: `/windows /install.ps1 200` and
`/windows/ /install.ps1 200`. A `200` rule is a rewrite, not a redirect, so `irm` gets the script in
one response. Previews always carry it. Production carries it only once a signed Windows release is on
`downloads.agent-harbor.com/windows/latest/` and the script knows the publisher's identity EKU: until
then `generate-install-script` bundles `--without-windows`. See
[How to Add the Windows Signing Secrets](how-to-add-windows-signing-secrets.md).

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
│   │                  bundled install.sh                                 │   │
│   └─────────────────────────────────────────────────────────────────────┘   │
│                         │                                                   │
│                         ▼                                                   │
│   ┌────────────────────────────────────────────────────────────────────┐    │
│   │  Script detects OS:                                                │    │
│   │  • Debian/Ubuntu → apt.agent-harbor.com → apt install              │    │
│   │  • RHEL/Fedora   → yum.agent-harbor.com → dnf install              │    │
│   │  • macOS         → DMG from downloads.agent-harbor.com             │    │
│   │  • NixOS         → prints the NixOS module configuration           │    │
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
4. Enter project name: `agent-harbor-install`
5. Click **Create project**

### Prepare the Deployment Files

The install script needs to be served as plain text with the correct headers.

```bash
# Create a deployment directory
mkdir -p deploy-install-script

# Copy the install script as the index file
# Cloudflare Pages serves index.html at the root path
scripts/bundle-install-script.sh deploy-install-script
cp deploy-install-script/install.sh deploy-install-script/index.html

# Create _headers file to set Content-Type
cat > deploy-install-script/_headers << 'EOF'
/*
  Content-Type: text/plain; charset=utf-8
  X-Content-Type-Options: nosniff
EOF
```

### Upload to Cloudflare Pages

1. Go to your Pages project (`agent-harbor-install`)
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
install.agent-harbor.com  CNAME  agent-harbor-install.pages.dev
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

### Test the Windows Script

Once `/windows` is live:

```bash
curl -sI https://install.agent-harbor.com/windows | grep -i content-type   # text/plain; charset=utf-8
curl -s https://install.agent-harbor.com/windows | head -1                 # the PowerShell header, not #!/bin/sh
just test-install-script-windows-served --base-url https://install.agent-harbor.com
```

### Test Non-Interactive Mode

```bash
# No controlling terminal (CI, a detached job): confirmations take their default
curl -fsSL https://install.agent-harbor.com | setsid sh
```

Piping the script into `sh` does not by itself make it non-interactive: with a
controlling terminal it asks on `/dev/tty`. Only with no controlling terminal
does each confirmation take its default. A new installation proceeds; an
installed Agent Harbor is left unchanged and the script asks for `--yes` to
upgrade it.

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
        scripts/bundle-install-script.sh deploy-install-script
        cp deploy-install-script/install.sh deploy/index.html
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
        projectName: agent-harbor-install
        directory: deploy
```

## Alternative: Cloudflare R2 Hosting

If you prefer to use R2 (consistent with package repositories), you can host
the install script there instead of Pages.

### Create R2 Bucket

1. Go to **R2** > **Create bucket**
2. Name: `agent-harbor-install`
3. Enable public access in Settings
4. Add custom domain: `install.agent-harbor.com`

### Upload Script

```bash
# Configure rclone (if not already done)
export CLOUDFLARE_ACCOUNT_ID="your-account-id"
export R2_ACCESS_KEY_ID="your-access-key"
export R2_SECRET_ACCESS_KEY="your-secret-key"

# Upload with correct content-type
scripts/bundle-install-script.sh deploy-install-script
rclone copyto deploy-install-script/install.sh r2:install-agent-harbor-com/index.html \
  --header-upload "Content-Type: text/plain; charset=utf-8"
```

> **Note:** R2 doesn't support `_headers` files, so you need to set headers
> via the API or use Cloudflare Transform Rules.

## Updating the Install Script

1. Edit `install/` (never the generated bundle).
2. Run the unit tests (`just test-install-script-posix-entry` and the other `test-install-script-*`
   recipes) and the e2e (`just test-install-script-e2e ubuntu:24.04`).
3. The next release deploys it (`release.yml` `generate-install-script`). A branch deploys a preview
   (`nix-ci.yml` `build-install-script`).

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

1. Verify project name matches exactly: `agent-harbor-install`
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
