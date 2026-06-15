# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC27 — Build driver for the Family B (Ubuntu) AH base image.
#
# Targets:
#   ubuntu-image-aarch64    Build linux/arm64 image (loads into local docker).
#   ubuntu-image-x86_64     Build linux/amd64 image (loads into local docker).
#   ubuntu-image-multiarch  Build + push multi-arch manifest.
#
# Overrides:
#   INSTALLER_URL  URL or file:// path to install.sh. Defaults to public.
#   APT_REPO_URL   URL or file:// path to the apt repo. Defaults to public.
#   IMAGE          Full image reference (default: ah-linux-ubuntu-base).
#   TAG            Image tag (default: dev).
#
# Local-APT overlay example:
#   make ubuntu-image-aarch64 \
#     INSTALLER_URL=file:///srv/installer/install.sh \
#     APT_REPO_URL=file:///srv/local-apt
#
# Note: docker buildx with file:// URLs requires the host path to be
# bind-mounted into the build context. The SC15 harness wrapper
# `tests/sc15-incus/scripts/build-base-images.sh` handles this.

IMAGE         ?= ah-linux-ubuntu-base
TAG           ?= dev
INSTALLER_URL ?= https://install.agent-harbor.com/install.sh
APT_REPO_URL  ?= https://apt.agent-harbor.com
SKIP_GPG_CHECK ?= false

BUILD_ARGS = \
	--build-arg INSTALLER_URL=$(INSTALLER_URL) \
	--build-arg APT_REPO_URL=$(APT_REPO_URL) \
	--build-arg SKIP_GPG_CHECK=$(SKIP_GPG_CHECK)

.PHONY: ubuntu-image-aarch64 ubuntu-image-x86_64 ubuntu-image-multiarch help

help:
	@echo "Targets:"
	@echo "  ubuntu-image-aarch64    Build linux/arm64 (--load into local docker)"
	@echo "  ubuntu-image-x86_64     Build linux/amd64 (--load into local docker)"
	@echo "  ubuntu-image-multiarch  Build + push multi-arch manifest"
	@echo ""
	@echo "Variables:"
	@echo "  IMAGE=$(IMAGE)"
	@echo "  TAG=$(TAG)"
	@echo "  INSTALLER_URL=$(INSTALLER_URL)"
	@echo "  APT_REPO_URL=$(APT_REPO_URL)"

ubuntu-image-aarch64:
	docker buildx build \
		--platform linux/arm64 \
		$(BUILD_ARGS) \
		-t $(IMAGE):$(TAG)-arm64 \
		--load .

ubuntu-image-x86_64:
	docker buildx build \
		--platform linux/amd64 \
		$(BUILD_ARGS) \
		-t $(IMAGE):$(TAG)-amd64 \
		--load .

ubuntu-image-multiarch:
	docker buildx build \
		--platform linux/amd64,linux/arm64 \
		$(BUILD_ARGS) \
		-t $(IMAGE):$(TAG) \
		--push .
