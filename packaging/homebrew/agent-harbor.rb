# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Homebrew formula for Agent Harbor (unified package).
#
# M2: CLI and GUI are merged into a single package. On macOS, the primary
# distribution is the DMG app bundle which includes the Electron GUI, CLI
# binaries, and FSKit extension. This Homebrew formula installs the CLI
# components and Electron app for terminal-first users who prefer Homebrew.
#
# This formula is designed to live in the agent-harbor/homebrew-tap
# repository. During development it lives in-repo at packaging/homebrew/
# and is synced to the tap repository by the release pipeline.
#
# Installation: brew install agent-harbor/tap/agent-harbor
#
# See: https://docs.brew.sh/Formula-Cookbook

class AgentHarbor < Formula
  desc "AI coding agent orchestration platform with desktop GUI"
  depends_on "tmux"
  depends_on "node"
  homepage "https://agent-harbor.com"

  # The URL and sha256 are updated automatically by the release pipeline.
  # The placeholder values below allow `brew audit` to parse the formula.
  url "https://github.com/agent-harbor/homebrew-tap/releases/download/v0.0.0/ah-macos-arm64.tar.gz"
  sha256 "0000000000000000000000000000000000000000000000000000000000000000"
  license "AGPL-3.0-only"
  version "0.0.0"

  # Support both Apple Silicon and Intel Macs.
  on_arm do
    url "https://github.com/agent-harbor/homebrew-tap/releases/download/v#{version}/ah-macos-arm64.tar.gz"
    # sha256 is updated by the release pipeline
  end

  on_intel do
    url "https://github.com/agent-harbor/homebrew-tap/releases/download/v#{version}/ah-macos-x86_64.tar.gz"
    # sha256 is updated by the release pipeline
  end

  def install
    # `ah` loads a bundled ONNX Runtime dylib closure through a `@loader_path/lib`
    # rpath (the CLI tarball ships `lib/` next to the binary), so install `ah` into
    # libexec WITH its `lib/` sibling and symlink it into bin. A plain
    # `bin.install "ah"` would strip the sibling `lib/` and `ah` would abort at load
    # with `dyld: Library not loaded: @rpath/libonnxruntime.<ver>.dylib`. See 0.5.0 M2.
    libexec.install "ah"
    libexec.install "lib" if Dir.exist?("lib")
    bin.install_symlink libexec/"ah"

    bin.install "ah-fs-snapshots-daemon"
    bin.install "llm-api-proxy"

    # M2: Install ah-lib standard library
    (share/"agent-harbor/ah-lib").install Dir["ah-lib/*"] if Dir.exist?("ah-lib")

    # M2: Install Electron app if present in tarball
    if Dir.exist?("electron")
      (libexec/"electron").install Dir["electron/*"]
    end

    # Generate and install shell completions.
    generate_completions_from_executable(bin/"ah", "completions", shells: [:bash, :zsh, :fish])
  end

  test do
    assert_match "ah", shell_output("#{bin}/ah --version")
  end
end
