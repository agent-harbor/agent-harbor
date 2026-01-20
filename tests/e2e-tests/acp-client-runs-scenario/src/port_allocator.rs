// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Dynamic port allocator for avoiding port collisions in parallel tests.
//!
//! When tests run in parallel, hardcoded ports can cause collisions.
//! This module provides a simple mechanism to allocate unique ports
//! by binding to port 0 (which asks the OS for an available port)
//! and then releasing the socket.
//!
//! # Example
//!
//! ```no_run
//! use acp_client_runs_scenario::port_allocator::allocate_port;
//!
//! # async fn example() -> anyhow::Result<()> {
//! let port = allocate_port().await?;
//! // port is now guaranteed to be available (with race condition caveat)
//! println!("Using port {}", port);
//! # Ok(())
//! # }
//! ```
//!
//! # Race Condition Caveat
//!
//! There's a small race window between releasing the socket and the
//! test server binding to the port. In practice, this is rarely an issue
//! because:
//! 1. The OS typically doesn't immediately reuse recently-freed ports
//! 2. Tests start their servers immediately after allocation

use anyhow::{Context, Result};
use std::net::SocketAddr;
use tokio::net::TcpListener;

/// Allocate an available port by asking the OS.
///
/// This works by binding to port 0, which causes the OS to assign an
/// available port, then immediately releasing the socket and returning
/// the assigned port number.
///
/// # Returns
/// An available port number that can be used for a test server.
///
/// # Example
/// ```no_run
/// use acp_client_runs_scenario::port_allocator::allocate_port;
///
/// # async fn example() -> anyhow::Result<()> {
/// let port = allocate_port().await?;
/// println!("Allocated port: {}", port);
/// # Ok(())
/// # }
/// ```
pub async fn allocate_port() -> Result<u16> {
    // Bind to port 0 to get an OS-assigned available port
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("Failed to bind to port 0 for port allocation")?;

    // Get the assigned port
    let addr = listener.local_addr().context("Failed to get local address")?;
    let port = addr.port();

    // Drop the listener to release the port
    drop(listener);

    Ok(port)
}

/// Allocate multiple unique ports.
///
/// This is useful when a test needs multiple ports (e.g., for multiple
/// proxy instances).
///
/// # Arguments
/// * `count` - Number of ports to allocate
///
/// # Returns
/// A vector of available port numbers.
pub async fn allocate_ports(count: usize) -> Result<Vec<u16>> {
    let mut ports = Vec::with_capacity(count);
    for _ in 0..count {
        ports.push(allocate_port().await?);
    }
    Ok(ports)
}

/// Check if a port is available by attempting to bind to it.
///
/// # Arguments
/// * `port` - The port number to check
///
/// # Returns
/// `true` if the port is available, `false` otherwise.
pub async fn is_port_available(port: u16) -> bool {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    TcpListener::bind(addr).await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests allocate_port returns unprivileged port number.
    #[tokio::test]
    async fn test_allocate_port() {
        let port = allocate_port().await.expect("Should allocate port");
        // Port should be in valid range (OS typically assigns high ports)
        assert!(port > 0);
        assert!(port > 1024, "Port should be unprivileged");
    }

    /// Tests allocate_ports returns requested number of unique ports.
    #[tokio::test]
    async fn test_allocate_multiple_ports() {
        let ports = allocate_ports(5).await.expect("Should allocate 5 ports");
        assert_eq!(ports.len(), 5);

        // All ports should be unique
        let mut sorted = ports.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), 5, "All ports should be unique");
    }

    /// Tests is_port_available returns correct state before/after binding.
    #[tokio::test]
    async fn test_is_port_available() {
        // Allocate a port
        let port = allocate_port().await.expect("Should allocate port");

        // The port should be available (we released it)
        assert!(is_port_available(port).await);

        // Bind to it to make it unavailable
        let listener = TcpListener::bind(format!("127.0.0.1:{}", port))
            .await
            .expect("Should bind to allocated port");

        // Now it should not be available
        assert!(!is_port_available(port).await);

        // Release it
        drop(listener);

        // Should be available again
        assert!(is_port_available(port).await);
    }
}
