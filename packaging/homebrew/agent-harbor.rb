# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Homebrew formula for Agent Harbor CLI.
#
# This formula is designed to live in the agent-harbor/homebrew-tap
# repository. During development it lives in-repo at packaging/homebrew/
# and is synced to the tap repository by the release pipeline.
#
# Installation: brew install agent-harbor/tap/agent-harbor
#
# See: https://docs.brew.sh/Formula-Cookbook

class AgentHarbor < Formula
  desc "AI coding agent orchestration platform"
  depends_on "tmux"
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
    bin.install "ah"
    bin.install "ah-fs-snapshots-daemon"
    bin.install "llm-api-proxy"

    # Generate and install shell completions.
    generate_completions_from_executable(bin/"ah", "completions", shells: [:bash, :zsh, :fish])
  end

  test do
    assert_match "ah", shell_output("#{bin}/ah --version")
  end
end
