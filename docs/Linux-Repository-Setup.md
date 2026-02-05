# Linux Package Repository Setup

This document describes the APT and YUM package repository infrastructure for
Agent Harbor on Linux. Users can install and receive automatic updates through
their distribution's package manager.

## One-Line Installation (Recommended)

The easiest way to install Agent Harbor is using our install script:

```bash
curl -fsSL https://install.agentharbor.io | sh
```

This script automatically:

- Detects your Linux distribution
- Adds the appropriate package repository (APT or YUM)
- Installs the GPG signing key
- Installs Agent Harbor

**Options:**

```bash
# Preview what would happen without making changes
curl -fsSL https://install.agentharbor.io | sh -s -- --dry-run

# Skip verification after installation
curl -fsSL https://install.agentharbor.io | sh -s -- --skip-verify

# Show help
curl -fsSL https://install.agentharbor.io | sh -s -- --help
```

**Supported distributions:**

- Ubuntu 22.04+, Debian 11+, Pop!\_OS, Linux Mint
- Fedora 39+, RHEL 8+, CentOS Stream, Rocky Linux, AlmaLinux
- Amazon Linux 2023

For macOS, the script uses Homebrew automatically if installed.

**Security note:** If you prefer not to pipe to shell, see the manual
installation instructions below.

---

## Manual Installation

### Debian / Ubuntu (APT)

```bash
# Download and install the GPG key
curl -fsSL https://apt.agent-harbor.com/gpg-key.asc | sudo gpg --dearmor -o /etc/apt/keyrings/agent-harbor.gpg

# Add the repository
echo "deb [signed-by=/etc/apt/keyrings/agent-harbor.gpg] https://apt.agent-harbor.com stable main" | \
    sudo tee /etc/apt/sources.list.d/agent-harbor.list

# Update and install
sudo apt update
sudo apt install agent-harbor
```

### Fedora / RHEL / CentOS (YUM/DNF)

```bash
# Download repository configuration
sudo curl -fsSL https://yum.agent-harbor.com/agent-harbor.repo -o /etc/yum.repos.d/agent-harbor.repo

# Import the GPG key
sudo rpm --import https://yum.agent-harbor.com/gpg-key.asc

# Install
sudo dnf install agent-harbor
# Or on older systems: sudo yum install agent-harbor
```

## Repository URLs

| Repository | URL                            | Purpose                     |
| ---------- | ------------------------------ | --------------------------- |
| APT        | `https://apt.agent-harbor.com` | Debian/Ubuntu packages      |
| YUM        | `https://yum.agent-harbor.com` | Fedora/RHEL/CentOS packages |

## Supported Distributions

### APT Repository

- Ubuntu 22.04 LTS (Jammy Jellyfish)
- Ubuntu 24.04 LTS (Noble Numbat)
- Debian 12 (Bookworm)
- Debian 11 (Bullseye)

### YUM Repository

- Fedora 39, 40, 41
- RHEL 8, 9 (and derivatives: Rocky, AlmaLinux, CentOS Stream)
- Amazon Linux 2023

### Architectures

Both repositories provide packages for:

- `amd64` / `x86_64` (Intel/AMD 64-bit)
- `arm64` / `aarch64` (ARM 64-bit)

## Manual GPG Key Verification

For users who want to verify the GPG key before trusting it:

### APT

```bash
# Download the key
curl -fsSL https://apt.agent-harbor.com/gpg-key.asc -o agent-harbor.asc

# Show the key fingerprint
gpg --show-keys agent-harbor.asc

# Expected fingerprint (verify this matches):
# [FINGERPRINT WILL BE ADDED AFTER KEY GENERATION]

# After verification, import the key
sudo gpg --dearmor -o /etc/apt/keyrings/agent-harbor.gpg agent-harbor.asc
```

### YUM

```bash
# Download the key
curl -fsSL https://yum.agent-harbor.com/gpg-key.asc -o agent-harbor.asc

# Show the key fingerprint
gpg --show-keys agent-harbor.asc

# After verification, import the key
sudo rpm --import agent-harbor.asc
```

## Updating Agent Harbor

Once installed from the repository, Agent Harbor updates automatically with
your system's package manager:

```bash
# Debian/Ubuntu
sudo apt update && sudo apt upgrade

# Fedora/RHEL
sudo dnf upgrade
```

## Uninstalling

```bash
# Debian/Ubuntu
sudo apt remove agent-harbor
sudo rm /etc/apt/sources.list.d/agent-harbor.list
sudo rm /etc/apt/keyrings/agent-harbor.gpg

# Fedora/RHEL
sudo dnf remove agent-harbor
sudo rm /etc/yum.repos.d/agent-harbor.repo
```

---

# Maintainer Guide

The following sections are for maintainers who need to build and publish
repositories.

## Repository Infrastructure

### Architecture

```
                                  ┌─────────────────┐
                                  │  GitHub Actions │
                                  │   (release.yml) │
                                  └────────┬────────┘
                                           │
                    ┌──────────────────────┼──────────────────────┐
                    │                      │                      │
                    ▼                      ▼                      ▼
         ┌──────────────────┐   ┌──────────────────┐   ┌──────────────────┐
         │   build-linux    │   │  build-apt-repo  │   │  build-yum-repo  │
         │  (Nix bundlers)  │   │    (reprepro)    │   │  (createrepo_c)  │
         └────────┬─────────┘   └────────┬─────────┘   └────────┬─────────┘
                  │                      │                      │
                  └──────────────────────┼──────────────────────┘
                                         │
                                         ▼
                              ┌──────────────────────┐
                              │ upload-repo-cloudflare│
                              │      (rclone)        │
                              └──────────┬───────────┘
                                         │
                    ┌────────────────────┼────────────────────┐
                    │                                         │
                    ▼                                         ▼
         ┌──────────────────┐                      ┌──────────────────┐
         │  Cloudflare R2   │                      │  Cloudflare R2   │
         │ apt-agent-harbor │                      │ yum-agent-harbor │
         │        ↓         │                      │        ↓         │
         │apt.agent-harbor  │                      │yum.agent-harbor  │
         │      .com        │                      │      .com        │
         └──────────────────┘                      └──────────────────┘
```

### Components

1. **Nix Bundlers** - Generate `.deb` and `.rpm` packages from Nix derivations
2. **reprepro** - Build APT repository structure from `.deb` files
3. **createrepo_c** - Build YUM repository metadata from `.rpm` files
4. **rclone** - Upload repositories to Cloudflare R2
5. **Cloudflare R2** - Static file hosting with global CDN

## GPG Key Management

### Generating the Signing Key

The GPG key is generated once and stored securely. This is a manual one-time
process:

```bash
# Generate a key for package signing
gpg --full-generate-key

# Select:
# - Key type: RSA and RSA
# - Key size: 4096
# - Expiration: 0 (does not expire) or 2y (for rotation)
# - Name: Agent Harbor Signing Key
# - Email: security@agent-harbor.com

# Export the key ID (use the fingerprint from output)
export GPG_KEY_ID="<fingerprint>"

# Export the private key (store securely!)
gpg --armor --export-secret-keys "$GPG_KEY_ID" > agent-harbor-signing-key.asc

# Export the public key (this goes in the repository)
gpg --armor --export "$GPG_KEY_ID" > gpg-key.asc
```

### Storing the Key in GitHub Secrets

The private key must be stored as a GitHub Secret for CI:

1. Go to Repository Settings > Secrets and variables > Actions
2. Create the following secrets:

| Secret            | Description                                                           |
| ----------------- | --------------------------------------------------------------------- |
| `GPG_SIGNING_KEY` | Base64-encoded private key: `base64 -w0 agent-harbor-signing-key.asc` |
| `GPG_KEY_ID`      | Key fingerprint (40 hex characters)                                   |
| `GPG_PASSPHRASE`  | Key passphrase (if set during generation)                             |

### Key Rotation

When rotating the GPG key:

1. Generate a new key (as above)
2. Update GitHub Secrets
3. Publish the new public key to both repositories
4. Keep the old key available for a transition period
5. Update documentation with new fingerprint

## Cloudflare R2 Setup

### Creating Buckets

1. Log in to Cloudflare Dashboard
2. Navigate to R2 > Create bucket
3. Create two buckets:
   - `apt-agent-harbor`
   - `yum-agent-harbor`

### Configuring Public Access

For each bucket:

1. Go to bucket Settings > Public access
2. Enable "Allow public access"
3. Under "Custom domains", add:
   - `apt.agent-harbor.com` for the APT bucket
   - `yum.agent-harbor.com` for the YUM bucket

### Creating API Credentials

1. Go to R2 > Manage R2 API Tokens
2. Create a token with:
   - Object Read & Write permission
   - Apply to both buckets
3. Save the credentials for GitHub Secrets:

| Secret                     | Value                           |
| -------------------------- | ------------------------------- |
| `CLOUDFLARE_ACCOUNT_ID`    | Account ID (from dashboard URL) |
| `CLOUDFLARE_R2_ACCESS_KEY` | Access Key ID                   |
| `CLOUDFLARE_R2_SECRET_KEY` | Secret Access Key               |

### DNS Configuration

Add CNAME records pointing to your R2 bucket endpoints:

```
apt.agent-harbor.com  CNAME  <account-id>.r2.cloudflarestorage.com
yum.agent-harbor.com  CNAME  <account-id>.r2.cloudflarestorage.com
```

## Building Repositories Locally

### Prerequisites

Enter the Nix development shell (provides all required tools):

```bash
# From the repository root
direnv allow  # or: nix develop
```

### Build Packages

```bash
# Build all Linux packages
just bundle-deb
just bundle-rpm

# Packages are created in result-deb/ and result-rpm/
# Copy to dist/packages for repository building
mkdir -p dist/packages
cp -L result-deb/*.deb dist/packages/
cp -L result-rpm/*.rpm dist/packages/
```

### Build APT Repository

```bash
# With GPG signing
export GPG_KEY_ID="<your-key-fingerprint>"
just build-apt-repo

# Without signing (local testing only)
just build-apt-repo-unsigned

# Custom paths
just build-apt-repo dist/packages dist/apt-repo
```

### Build YUM Repository

```bash
# With GPG signing
export GPG_KEY_ID="<your-key-fingerprint>"
just build-yum-repo

# Without signing (local testing only)
just build-yum-repo-unsigned
```

### Verify Repositories

Test that the repositories work correctly in containers:

```bash
# Test APT repository
just verify-apt-repo dist/apt-repo

# Test YUM repository
just verify-yum-repo dist/yum-repo

# Test remote repositories (after upload)
just verify-apt-repo https://apt.agent-harbor.com
just verify-yum-repo https://yum.agent-harbor.com
```

### Upload to Cloudflare R2

```bash
# Set credentials
export CLOUDFLARE_ACCOUNT_ID="<account-id>"
export CLOUDFLARE_R2_ACCESS_KEY="<access-key>"
export CLOUDFLARE_R2_SECRET_KEY="<secret-key>"

# Dry run (see what would be uploaded)
just upload-repos-dry-run

# Upload both repositories
just upload-repos

# Upload only one repository
just upload-repos-apt
just upload-repos-yum
```

## CI/CD Integration

The release workflow (`.github/workflows/release.yml`) automates repository
updates on every release:

```yaml
# Excerpt from release.yml - repository update job
build-and-upload-repos:
  name: Build and upload package repositories
  needs: [build-linux, verify-linux-packages]
  runs-on: [self-hosted, nixos, x86-64-v3]

  steps:
    - uses: actions/checkout@v5

    - name: Download Linux packages
      uses: actions/download-artifact@v4
      with:
        name: linux-packages
        path: dist/packages/

    - name: Import GPG signing key
      run: |
        echo "${{ secrets.GPG_SIGNING_KEY }}" | base64 -d | gpg --import

    - name: Build APT repository
      env:
        GPG_KEY_ID: ${{ secrets.GPG_KEY_ID }}
      run: just build-apt-repo dist/packages dist/apt-repo

    - name: Build YUM repository
      env:
        GPG_KEY_ID: ${{ secrets.GPG_KEY_ID }}
      run: just build-yum-repo dist/packages dist/yum-repo

    - name: Upload repositories to Cloudflare R2
      env:
        CLOUDFLARE_ACCOUNT_ID: ${{ secrets.CLOUDFLARE_ACCOUNT_ID }}
        CLOUDFLARE_R2_ACCESS_KEY: ${{ secrets.CLOUDFLARE_R2_ACCESS_KEY }}
        CLOUDFLARE_R2_SECRET_KEY: ${{ secrets.CLOUDFLARE_R2_SECRET_KEY }}
      run: just upload-repos
```

## Repository Structure Reference

### APT Repository

```
dist/apt-repo/
├── conf/
│   ├── distributions       # reprepro configuration
│   └── options
├── db/                     # reprepro internal database
├── dists/
│   └── stable/
│       ├── InRelease       # Signed release file (inline signature)
│       ├── Release         # Unsigned release file
│       ├── Release.gpg     # Detached GPG signature
│       └── main/
│           ├── binary-amd64/
│           │   ├── Packages
│           │   └── Packages.gz
│           └── binary-arm64/
│               ├── Packages
│               └── Packages.gz
├── pool/
│   └── main/
│       └── a/
│           └── agent-harbor/
│               ├── agent-harbor_X.Y.Z_amd64.deb
│               └── agent-harbor_X.Y.Z_arm64.deb
├── gpg-key.asc             # Public GPG key
└── README.md
```

### YUM Repository

```
dist/yum-repo/
├── packages/
│   ├── agent-harbor-X.Y.Z.x86_64.rpm
│   └── agent-harbor-X.Y.Z.aarch64.rpm
├── repodata/
│   ├── repomd.xml          # Repository metadata index
│   ├── repomd.xml.asc      # GPG signature of repomd.xml
│   ├── primary.xml.gz      # Package metadata
│   ├── filelists.xml.gz    # File listings
│   ├── other.xml.gz        # Changelog and other data
│   └── *-primary.sqlite.bz2  # SQLite database (optional)
├── gpg-key.asc             # Public GPG key
├── agent-harbor.repo       # YUM repository configuration file
└── README.md
```

## Troubleshooting

### GPG Key Issues

**Error: "GPG key not found in keyring"**

```bash
# List available keys
gpg --list-keys --keyid-format long

# Import the key if missing
gpg --import /path/to/signing-key.asc
```

**Error: "GPG signing failed"**

```bash
# Check if gpg-agent is running
gpgconf --kill gpg-agent
gpgconf --launch gpg-agent

# For CI, ensure GPG_TTY is set
export GPG_TTY=$(tty)
```

### reprepro Errors

**Error: "Package already exists in repository"**

```bash
# Remove old version before adding new
reprepro -b dist/apt-repo remove stable agent-harbor
```

### Upload Issues

**Error: "Missing required environment variables"**

Ensure all Cloudflare credentials are set:

```bash
echo "CLOUDFLARE_ACCOUNT_ID: ${CLOUDFLARE_ACCOUNT_ID:-(not set)}"
echo "CLOUDFLARE_R2_ACCESS_KEY: ${CLOUDFLARE_R2_ACCESS_KEY:-(not set)}"
echo "CLOUDFLARE_R2_SECRET_KEY: ${CLOUDFLARE_R2_SECRET_KEY:-(not set)}"
```

**Error: "AccessDenied" during upload**

Verify the R2 API token has write permissions for both buckets.

## References

- [Debian Repository Format](https://wiki.debian.org/DebianRepository/Format)
- [Creating Debian repositories with reprepro](https://blog.packagecloud.io/how-to-create-debian-repository-with-reprepro/)
- [reprepro man page](https://manpages.debian.org/reprepro)
- [createrepo_c documentation](https://createrepo.baseurl.org/)
- [DNF Repository Configuration](https://dnf.readthedocs.io/en/latest/conf_ref.html)
- [Cloudflare R2 Documentation](https://developers.cloudflare.com/r2/)
- [rclone S3/R2 Configuration](https://rclone.org/s3/#cloudflare-r2)
