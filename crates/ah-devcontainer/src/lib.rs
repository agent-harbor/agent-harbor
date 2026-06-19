// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Devcontainer lifecycle manager for Agent Harbor.
//!
//! This crate provides a high-level interface for managing development containers
//! defined by the [devcontainer.json specification](https://containers.dev/implementors/json_reference/).
//! It wraps the lower-level [`ah_container_runtime`] primitives to offer:
//!
//! - Parsing of `devcontainer.json` configuration files (image, build, mounts, env, ports)
//! - Building devcontainer images from Dockerfile specifications
//! - Starting containers with correct mounts, environment variables, and port forwarding
//! - Executing commands and transferring files into/out of running containers
//! - Automatic cleanup on process exit via a drop handler
//!
//! The REST access point port is always exposed to the host, enabling communication
//! between the host orchestrator and the agent running inside the container.
//!
//! # Architecture
//!
//! [`DevcontainerManager`](manager::DevcontainerManager) wraps a
//! [`DockerContainerManager`](ah_container_runtime::docker::DockerContainerManager) and
//! translates [`DevcontainerConfig`](config::DevcontainerConfig) into the
//! [`ContainerConfig`](ah_container_runtime::lifecycle::ContainerConfig) expected by the
//! container runtime layer.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod bootstrap;
pub mod config;
mod diagnostics;
pub mod manager;
