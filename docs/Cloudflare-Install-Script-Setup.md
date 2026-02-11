# Cloudflare Install Script Hosting

This document describes how to host the Agent Harbor install script at
`install.agent-harbor.com` using Cloudflare Pages.

## Overview

The install script (`scripts/install.sh`) is hosted as a static file on
Cloudflare Pages, providing global CDN distribution and HTTPS by default.

**URL:** `https://install.agent-harbor.com`

**Usage:**

```bash
curl -fsSL https://install.agent-harbor.com | sh
```

## Setup Instructions

### 1. Create Cloudflare Pages Project

1. Log in to [Cloudflare Dashboard](https://dash.cloudflare.com)
2. Navigate to **Workers & Pages** > **Pages**
3. Click **Create application** > **Pages** > **Direct Upload**
4. Name the project: `install-agent-harbor-com`

### 2. Upload the Install Script

Create a deployment directory with the install script as index:

```bash
# Create deployment directory
mkdir -p deploy-install-script

# Copy the install script as the index file
# Cloudflare Pages serves files without extensions when accessed without path
cp scripts/install.sh deploy-install-script/index.html

# Create a _headers file for correct content-type
cat > deploy-install-script/_headers <<'EOF'
/*
  Content-Type: text/plain; charset=utf-8
  X-Content-Type-Options: nosniff
EOF
```

Then upload via Cloudflare Dashboard:

1. Go to the Pages project
2. Click **Upload assets**
3. Upload the contents of `deploy-install-script/`

### 3. Configure Custom Domain

1. In the Pages project settings, go to **Custom domains**
2. Add `install.agent-harbor.com`
3. If using Cloudflare DNS for the domain, it will auto-configure
4. Otherwise, add the CNAME record:
   ```
   install.agent-harbor.com  CNAME  install-agent-harbor-com.pages.dev
   ```

### 4. Configure Headers (Alternative: \_headers file)

If not using `_headers` file, configure in **Settings** > **Functions** > **Headers**:

| Path | Header                   | Value                       |
| ---- | ------------------------ | --------------------------- |
| `/*` | `Content-Type`           | `text/plain; charset=utf-8` |
| `/*` | `X-Content-Type-Options` | `nosniff`                   |

## CI/CD Integration

The install script can be automatically deployed on release using GitHub Actions:

```yaml
# In .github/workflows/release.yml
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
        cat > deploy/_headers <<'EOF'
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

**Required GitHub Secrets:**

| Secret                  | Description                                     |
| ----------------------- | ----------------------------------------------- |
| `CLOUDFLARE_API_TOKEN`  | Cloudflare API token with Pages edit permission |
| `CLOUDFLARE_ACCOUNT_ID` | Cloudflare account ID                           |

## Alternative: Cloudflare R2 Hosting

If you prefer using R2 (same as the package repositories):

1. Create bucket: `install-agent-harbor-com`
2. Enable public access
3. Configure custom domain: `install.agent-harbor.com`
4. Upload script:
   ```bash
   rclone copyto scripts/install.sh r2:install-agent-harbor-com/index.html \
     --header-upload "Content-Type: text/plain"
   ```

## Verification

After deployment, verify the script is accessible:

```bash
# Test download
curl -fsSL https://install.agent-harbor.com | head -20

# Test dry-run (should show detection output)
curl -fsSL https://install.agent-harbor.com | sh -s -- --dry-run

# Test help
curl -fsSL https://install.agent-harbor.com | sh -s -- --help
```

## Troubleshooting

### Script downloads as HTML

Ensure the `Content-Type` header is set to `text/plain`, not `text/html`.
Check the `_headers` file is deployed correctly.

### CORS errors

CORS is not needed for curl/wget. If you need to fetch from JavaScript,
add CORS headers in `_headers`:

```
/*
  Access-Control-Allow-Origin: *
```

### Certificate errors

Cloudflare Pages automatically provisions TLS certificates. If you see
certificate errors:

1. Wait 15 minutes for certificate provisioning
2. Verify custom domain is properly configured
3. Check DNS propagation: `dig install.agent-harbor.com`

## References

- [Cloudflare Pages Documentation](https://developers.cloudflare.com/pages/)
- [Pages Custom Domains](https://developers.cloudflare.com/pages/configuration/custom-domains/)
- [Pages Headers Configuration](https://developers.cloudflare.com/pages/configuration/headers/)
- [Pages GitHub Action](https://github.com/cloudflare/pages-action)
