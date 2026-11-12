// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A test-owned PostgreSQL cluster that **requires passwords**, for the
//! broker's tests and the daemon's.
//!
//! The repository's ephemeral PostgreSQL (`scripts/with-ephemeral-postgres.sh`)
//! trusts every loopback connection, so it cannot show that the broker
//! authenticates upstream. This cluster is built from the same binaries
//! (`initdb`, `pg_ctl`, `psql` from the development shell) with a
//! `pg_hba.conf` that asks loopback TCP clients for SCRAM-SHA-256, and,
//! for roles created for it, MD5 or a cleartext password. Its administrative
//! connection is the Unix socket in the cluster's own directory. A missing
//! binary **fails** the test that asked for a cluster; it never skips.

use ah_process_output::ReliableWaitWithOutput;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// How a role authenticates over TCP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleAuth {
    Scram,
    Md5,
    Password,
}

/// A running cluster, stopped and removed on drop.
pub struct PgCluster {
    _dir: tempfile::TempDir,
    data: PathBuf,
    socket_dir: PathBuf,
    port: u16,
}

fn tool(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!(
        "`{name}` is not on PATH; the endpoint broker tests need the PostgreSQL server binaries \
         of the development shell (run them through `just`)"
    );
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .expect("reserve a loopback port")
}

impl PgCluster {
    /// Create and start a cluster under `parent` (a directory the caller
    /// owns; the system temporary directory when `None`).
    pub fn start(parent: Option<&Path>) -> Self {
        let dir = match parent {
            Some(parent) => tempfile::Builder::new().prefix("ah-endpoint-pg-").tempdir_in(parent),
            None => tempfile::Builder::new().prefix("ah-endpoint-pg-").tempdir(),
        }
        .expect("cluster directory");
        let data = dir.path().join("data");
        let socket_dir = dir.path().join("socket");
        std::fs::create_dir_all(&socket_dir).expect("socket directory");
        let status = Command::new(tool("initdb"))
            .arg("-D")
            .arg(&data)
            .args([
                "--username=postgres",
                "--auth-local=trust",
                "--auth-host=scram-sha-256",
                "--encoding=UTF8",
                "--no-locale",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run initdb");
        assert!(status.success(), "initdb failed");
        // Roles named md5_* authenticate with MD5, password_* with a
        // cleartext password; everyone else with SCRAM. Rules are matched in
        // order.
        std::fs::write(
            data.join("pg_hba.conf"),
            "local all all trust\n\
             host all /^md5_ 127.0.0.1/32 md5\n\
             host all /^password_ 127.0.0.1/32 password\n\
             host all all 127.0.0.1/32 scram-sha-256\n",
        )
        .expect("pg_hba.conf");
        let port = free_port();
        let log = dir.path().join("server.log");
        let options = format!(
            "-p {port} -k {} -c listen_addresses=127.0.0.1 -c fsync=off -c full_page_writes=off \
             -c synchronous_commit=off -c log_statement=none",
            socket_dir.display()
        );
        let status = Command::new(tool("pg_ctl"))
            .arg("-D")
            .arg(&data)
            .args(["-w", "-l"])
            .arg(&log)
            .args(["-o", &options, "start"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run pg_ctl start");
        assert!(
            status.success(),
            "pg_ctl start failed; see {}",
            log.display()
        );
        Self {
            _dir: dir,
            data,
            socket_dir,
            port,
        }
    }

    /// The TCP port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Run SQL as the superuser over the Unix socket, fed on stdin so no
    /// value appears in a process's arguments; its unaligned output.
    ///
    /// # Panics
    ///
    /// When `psql` fails.
    pub fn admin(&self, database: &str, sql: &str) -> String {
        let mut child = Command::new(tool("psql"))
            .arg("-h")
            .arg(&self.socket_dir)
            .args([
                "-p",
                &self.port.to_string(),
                "-U",
                "postgres",
                "-d",
                database,
            ])
            .args(["-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run psql");
        child
            .stdin
            .take()
            .expect("psql stdin")
            .write_all(sql.as_bytes())
            .expect("write SQL");
        let output = child.reliable_wait_with_output().expect("psql output");
        assert!(
            output.status.success(),
            "psql failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Create a login role with `password`, stored so that `auth` is the
    /// method the server asks for.
    pub fn create_role(&self, name: &str, password: &str, auth: RoleAuth) {
        let encryption = match auth {
            RoleAuth::Md5 => "md5",
            RoleAuth::Scram | RoleAuth::Password => "scram-sha-256",
        };
        let password = password.replace('\'', "''");
        self.admin(
            "postgres",
            &format!(
                "SET password_encryption = '{encryption}';\n\
                 CREATE ROLE \"{name}\" LOGIN PASSWORD '{password}';\n"
            ),
        );
    }
}

impl Drop for PgCluster {
    fn drop(&mut self) {
        let _ = Command::new(tool("pg_ctl"))
            .arg("-D")
            .arg(&self.data)
            .args(["-m", "immediate", "stop"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}
