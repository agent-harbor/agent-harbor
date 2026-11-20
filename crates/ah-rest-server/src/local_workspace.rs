// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session's working directory as a path on this server's own filesystem.
//!
//! `Session::workspace.mount_path` is where the session's agent works. For a
//! session this server runs (or one its executors run) that is a directory
//! this server may open: snapshot it, run `git` in it, read its organization
//! configuration, hold a proposal in it. A direct session another machine's
//! daemon registered (`PUT /api/v1/sessions/{id}/direct`,
//! [`Session::registered_by_origin`]) carries the working directory that
//! daemon reported (`specs/Auto-Daemonization.md` AD-AREQ6, operator decision
//! of 2026-11-18): a path on *that* machine, shown to people, never one to
//! open here. A path of the same name on this server is someone else's
//! directory, or nothing.
//!
//! Every use of a session's working directory on this server's filesystem
//! reads it through [`local_mount_path`], which answers such a session with
//! the empty path, exactly what those uses saw before the working directory
//! was reported (it was withheld and stored empty): each of them already
//! refuses or skips a session with no working directory. Uses that only show
//! the path (the session's detail, the ACP view) read the field itself.

use ah_rest_api_contract::Session;

/// `session`'s working directory as a path on this server's filesystem: its
/// `workspace.mount_path`, or `""` for a session another machine registered
/// ([`Session::registered_by_origin`]), whose working directory is a path on
/// that machine. See the module documentation.
pub fn local_mount_path(session: &Session) -> &str {
    if session.registered_by_origin {
        ""
    } else {
        session.workspace.mount_path.as_str()
    }
}
