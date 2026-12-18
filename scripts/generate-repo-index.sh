#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Generate index.html landing pages for package repository domains.
#
# Each repository domain (apt.agent-harbor.com, yum.agent-harbor.com, etc.)
# should serve a human-readable landing page at its root URL. This script
# generates those index.html files with setup instructions for each
# repository type.
#
# Usage:
#   ./scripts/generate-repo-index.sh [OPTIONS]
#
# Options:
#   --apt-repo DIR     APT repository directory (default: dist/apt-repo)
#   --yum-repo DIR     YUM repository directory (default: dist/yum-repo)
#   --apk-repo DIR     Alpine APK repository directory (default: dist/apk-repo)
#   --arch-repo DIR    Arch Linux repository directory (default: dist/arch-repo)
#   --version VER      Package version to display (default: extracted from git tag)
#   -h, --help         Show this help message
#
# The generated pages are minimal, self-contained HTML with no external
# dependencies. They include:
#   - Repository description and supported distributions
#   - Copy-paste installation commands
#   - Links to documentation

set -euo pipefail

# Default values
APT_REPO_DIR="dist/apt-repo"
YUM_REPO_DIR="dist/yum-repo"
APK_REPO_DIR="dist/apk-repo"
ARCH_REPO_DIR="dist/arch-repo"
VERSION="${GITHUB_REF_NAME:-v0.0.0}"
VERSION="${VERSION#v}" # Strip leading 'v'

# Parse arguments
while [[ $# -gt 0 ]]; do
  case $1 in
  --apt-repo)
    APT_REPO_DIR="$2"
    shift 2
    ;;
  --yum-repo)
    YUM_REPO_DIR="$2"
    shift 2
    ;;
  --apk-repo)
    APK_REPO_DIR="$2"
    shift 2
    ;;
  --arch-repo)
    ARCH_REPO_DIR="$2"
    shift 2
    ;;
  --version)
    VERSION="$2"
    shift 2
    ;;
  -h | --help)
    echo "Usage: $0 [OPTIONS]"
    echo ""
    echo "Options:"
    echo "  --apt-repo DIR     APT repo directory (default: dist/apt-repo)"
    echo "  --yum-repo DIR     YUM repo directory (default: dist/yum-repo)"
    echo "  --apk-repo DIR     Alpine APK repo directory (default: dist/apk-repo)"
    echo "  --arch-repo DIR    Arch repo directory (default: dist/arch-repo)"
    echo "  --version VER      Package version (default: from git tag)"
    echo "  -h, --help         Show this help message"
    exit 0
    ;;
  *)
    echo "Unknown option: $1" >&2
    exit 1
    ;;
  esac
done

# Common HTML head and style shared by all pages
html_head() {
  local title="$1"
  cat <<HTMLHEAD
<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>${title}</title>
  <style>
    :root { --bg: #0d1117; --fg: #c9d1d9; --accent: #58a6ff; --code-bg: #161b22; --border: #30363d; }
    * { box-sizing: border-box; margin: 0; padding: 0; }
    body { font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Helvetica, Arial, sans-serif; background: var(--bg); color: var(--fg); line-height: 1.6; padding: 2rem; max-width: 800px; margin: 0 auto; }
    h1 { color: var(--accent); margin-bottom: 0.5rem; font-size: 1.8rem; }
    h2 { color: var(--fg); margin-top: 2rem; margin-bottom: 0.5rem; font-size: 1.3rem; border-bottom: 1px solid var(--border); padding-bottom: 0.3rem; }
    p { margin: 0.5rem 0; }
    pre { background: var(--code-bg); border: 1px solid var(--border); border-radius: 6px; padding: 1rem; overflow-x: auto; margin: 0.5rem 0; font-size: 0.9rem; }
    code { font-family: "SFMono-Regular", Consolas, "Liberation Mono", Menlo, monospace; }
    a { color: var(--accent); text-decoration: none; }
    a:hover { text-decoration: underline; }
    .badge { display: inline-block; background: var(--code-bg); border: 1px solid var(--border); border-radius: 4px; padding: 0.2rem 0.5rem; font-size: 0.85rem; margin-right: 0.5rem; }
    .footer { margin-top: 3rem; padding-top: 1rem; border-top: 1px solid var(--border); font-size: 0.85rem; color: #8b949e; }
  </style>
</head>
<body>
HTMLHEAD
}

html_footer() {
  cat <<'HTMLFOOTER'
  <div class="footer">
    <p><a href="https://agent-harbor.com">Agent Harbor</a> &mdash; AI Agent Workspace Manager</p>
    <p><a href="https://github.com/agent-harbor/agent-harbor-public">GitHub</a> &middot; <a href="https://docs.agent-harbor.com">Documentation</a></p>
  </div>
</body>
</html>
HTMLFOOTER
}

# Generate APT index.html
generate_apt_index() {
  local dir="$1"
  [[ -d "$dir" ]] || return 0
  echo "Generating APT index.html in ${dir}..."
  cat >"${dir}/index.html" <<APTHTML
$(html_head "Agent Harbor APT Repository")
  <h1>Agent Harbor APT Repository</h1>
  <p><span class="badge">v${VERSION}</span> Debian / Ubuntu package repository</p>

  <h2>Quick Install</h2>
  <pre><code>curl -fsSL https://apt.agent-harbor.com/gpg-key.asc | sudo gpg --dearmor -o /etc/apt/keyrings/agent-harbor.gpg
echo "deb [signed-by=/etc/apt/keyrings/agent-harbor.gpg] https://apt.agent-harbor.com stable main" | \\
    sudo tee /etc/apt/sources.list.d/agent-harbor.list
sudo apt update
sudo apt install agent-harbor</code></pre>

  <h2>Available Packages</h2>
  <p><code>agent-harbor</code> &mdash; Agent Harbor: the CLI and the desktop app (install this)</p>
  <p><code>agent-harbor-fs</code> &mdash; AgentHarborFS, installed with agent-harbor</p>
  <p><code>agent-harbor-ai-tools</code> &mdash; the bundled AI coding agents, installed with agent-harbor</p>

  <h2>Supported Distributions</h2>
  <p>Ubuntu 22.04+, Debian 12+, Pop!_OS, Linux Mint, and other Debian-based distributions.</p>

  <h2>GPG Key</h2>
  <p>Repository packages are signed. The public key is available at <a href="/gpg-key.asc">/gpg-key.asc</a>.</p>

  <h2>Documentation</h2>
  <p>See the <a href="https://docs.agent-harbor.com/getting-started/installation">installation guide</a> for detailed instructions.</p>
$(html_footer)
APTHTML
  echo "  Created ${dir}/index.html"
}

# Generate YUM index.html
generate_yum_index() {
  local dir="$1"
  [[ -d "$dir" ]] || return 0
  echo "Generating YUM index.html in ${dir}..."
  cat >"${dir}/index.html" <<YUMHTML
$(html_head "Agent Harbor YUM Repository")
  <h1>Agent Harbor YUM Repository</h1>
  <p><span class="badge">v${VERSION}</span> Fedora / RHEL / CentOS package repository</p>

  <h2>Quick Install</h2>
  <pre><code>sudo curl -fsSL https://yum.agent-harbor.com/agent-harbor.repo -o /etc/yum.repos.d/agent-harbor.repo
sudo rpm --import https://yum.agent-harbor.com/gpg-key.asc
sudo dnf install agent-harbor</code></pre>

  <h2>Available Packages</h2>
  <p><code>agent-harbor</code> &mdash; Agent Harbor: the CLI and the desktop app (install this)</p>
  <p><code>agent-harbor-fs</code> &mdash; AgentHarborFS, installed with agent-harbor</p>
  <p><code>agent-harbor-ai-tools</code> &mdash; the bundled AI coding agents, installed with agent-harbor</p>

  <h2>Supported Distributions</h2>
  <p>Fedora 39+, RHEL 8+, CentOS Stream, Rocky Linux, AlmaLinux, Amazon Linux 2023.</p>

  <h2>GPG Key</h2>
  <p>Repository packages are signed. The public key is available at <a href="/gpg-key.asc">/gpg-key.asc</a>.</p>

  <h2>Documentation</h2>
  <p>See the <a href="https://docs.agent-harbor.com/getting-started/installation">installation guide</a> for detailed instructions.</p>
$(html_footer)
YUMHTML
  echo "  Created ${dir}/index.html"
}

# Generate Alpine APK index.html
generate_apk_index() {
  local dir="$1" key_file key_name="&lt;keyname&gt;.rsa.pub"
  [[ -d "$dir" ]] || return 0
  echo "Generating Alpine APK index.html in ${dir}..."
  # The key the repository serves (build-alpine-repo.sh writes keys/<keyname>.rsa.pub).
  for key_file in "${dir}"/keys/*.rsa.pub; do
    [[ -f "$key_file" ]] && key_name="$(basename "$key_file")"
  done
  cat >"${dir}/index.html" <<APKHTML
$(html_head "Agent Harbor Alpine Repository")
  <h1>Agent Harbor Alpine Repository</h1>
  <p><span class="badge">v${VERSION}</span> Alpine Linux package repository</p>

  <h2>Quick Install</h2>
  <p>The install script checks the key against the SHA-256 it pins:</p>
  <pre><code>curl -fsSL https://install.agent-harbor.com | sh</code></pre>
  <p>By hand, after checking the key:</p>
  <pre><code>wget -P /etc/apk/keys/ https://apk.agent-harbor.com/keys/${key_name}
echo "https://apk.agent-harbor.com/v3.19/main" >> /etc/apk/repositories
apk update
apk add agent-harbor-keys agent-harbor</code></pre>

  <h2>Available Packages</h2>
  <p><code>agent-harbor</code> &mdash; Agent Harbor's CLI core (the desktop app needs glibc and is not supported on Alpine)</p>
  <p><code>agent-harbor-fs</code> &mdash; AgentHarborFS, installed with agent-harbor</p>
  <p><code>agent-harbor-ai-tools</code> &mdash; the bundled AI coding agents, installed with agent-harbor</p>
  <p><code>agent-harbor-keys</code> &mdash; the key the repository is signed with, installed with agent-harbor</p>

  <h2>Supported Versions</h2>
  <p>Alpine Linux 3.19+</p>

  <h2>Documentation</h2>
  <p>See the <a href="https://docs.agent-harbor.com/getting-started/installation">installation guide</a> for detailed instructions.</p>
$(html_footer)
APKHTML
  echo "  Created ${dir}/index.html"
}

# Generate Arch Linux index.html
generate_arch_index() {
  local dir="$1"
  [[ -d "$dir" ]] || return 0
  echo "Generating Arch Linux index.html in ${dir}..."
  cat >"${dir}/index.html" <<ARCHHTML
$(html_head "Agent Harbor Arch Linux Repository")
  <h1>Agent Harbor Arch Linux Repository</h1>
  <p><span class="badge">v${VERSION}</span> Arch Linux / Manjaro package repository</p>

  <h2>Quick Install</h2>
  <p>The install script checks the keys against the fingerprints it pins:</p>
  <pre><code>curl -fsSL https://install.agent-harbor.com | sh</code></pre>
  <p>By hand, after checking each key's fingerprint:</p>
  <pre><code>curl -fsSL https://arch.agent-harbor.com/agent-harbor-archive-keyring.asc -o agent-harbor-keys.asc
gpg --show-keys agent-harbor-keys.asc
sudo pacman-key --init
sudo pacman-key --add agent-harbor-keys.asc
sudo pacman-key --lsign-key &lt;FINGERPRINT&gt;

# Add repository to /etc/pacman.conf
cat &lt;&lt; 'EOF' | sudo tee -a /etc/pacman.conf

[agent-harbor]
SigLevel = Required DatabaseRequired
Server = https://arch.agent-harbor.com/\$arch
EOF

sudo pacman -Syu agent-harbor-keyring agent-harbor</code></pre>

  <h2>Available Packages</h2>
  <p><code>agent-harbor</code> &mdash; Agent Harbor: the CLI and the desktop app (install this)</p>
  <p><code>agent-harbor-fs</code> &mdash; AgentHarborFS, installed with agent-harbor</p>
  <p><code>agent-harbor-ai-tools</code> &mdash; the bundled AI coding agents, installed with agent-harbor</p>
  <p><code>agent-harbor-keyring</code> &mdash; the keys the repository is signed with, installed with agent-harbor</p>

  <h2>Supported Distributions</h2>
  <p>Arch Linux, Manjaro, EndeavourOS, and other Arch-based distributions.</p>

  <h2>Signing Keys</h2>
  <p>The database and every package are signed. The keys are at <a href="/agent-harbor-archive-keyring.asc">/agent-harbor-archive-keyring.asc</a>.</p>

  <h2>Documentation</h2>
  <p>See the <a href="https://docs.agent-harbor.com/getting-started/installation">installation guide</a> for detailed instructions.</p>
$(html_footer)
ARCHHTML
  echo "  Created ${dir}/index.html"
}

# Generate all index pages
generate_apt_index "${APT_REPO_DIR}"
generate_yum_index "${YUM_REPO_DIR}"
generate_apk_index "${APK_REPO_DIR}"
generate_arch_index "${ARCH_REPO_DIR}"

echo ""
echo "Repository index pages generated."
