// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor's **in-sandbox permission-prompt relay**: a byte pump with no
//! authority.
//!
//! Claude Code spawns its `--permission-prompt-tool` server itself, over
//! stdio, which means that server runs inside the agent's sandbox as a child
//! of the agent. `specs/Agent-Safety-Prompts.md` § "The headless surface
//! cannot be a server inside the sandbox" works out why the *gate* cannot
//! live there: both of its measurements are records at a path the sandboxed
//! agent must never learn, and a child of that agent either learns the path
//! or cannot read them. So the gate runs on the host
//! ([`ah_agents::safety_permission_prompt::serve_unix`]) and this program is
//! what Claude Code actually spawns.
//!
//! It copies stdin to the socket and the socket to stdout. That is all it
//! does, and the fact that it is all it does is the security property:
//!
//! - **It never parses a message.** It has no JSON parser, no knowledge of
//!   the permission-prompt schema and no branch on content, so there is no
//!   input that makes it answer one way rather than another.
//! - **It can only ever emit what the host sent.** Every byte on its stdout
//!   came off the socket. It cannot manufacture an `allow` because it cannot
//!   manufacture anything.
//! - **It is told one thing**, the socket path in
//!   [`PERMISSION_PROMPT_SOCKET_ENV`]. Not the session state directory, not
//!   the records, not the decision log. Knowing where to ask is not knowing
//!   how to answer.
//! - **It fails closed by being useless.** With no socket named, or none it
//!   can connect to, it writes nothing on stdout and exits non-zero. Claude
//!   Code then has a permission-prompt host that answers nothing, and its own
//!   rule for a tool call it cannot get an approval for is to deny it
//!   (2.1.272: `"The permission prompt tool is no longer available — its MCP
//!   server is not connected in this session."`). A relay that guessed in
//!   either direction would be worse than one that stops.
//!
//! Diagnostics go to **stderr**, never stdout: stdout is the JSON-RPC
//! channel, and anything of ours on it would corrupt the protocol.

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    use std::io::{Read as _, Write as _};
    use std::os::unix::net::UnixStream;

    use ah_agents::safety_permission_prompt::PERMISSION_PROMPT_SOCKET_ENV;

    let Some(socket) = std::env::var_os(PERMISSION_PROMPT_SOCKET_ENV)
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
    else {
        return refuse(&format!(
            "{PERMISSION_PROMPT_SOCKET_ENV} is not set, so there is no host-side safety-prompt \
             gate to relay to. This session has no permission-prompt host; nothing is approved."
        ));
    };

    let stream = match UnixStream::connect(&socket) {
        Ok(stream) => stream,
        Err(error) => {
            return refuse(&format!(
                "could not reach the host-side safety-prompt gate at {} ({error}). This \
                 session has no permission-prompt host; nothing is approved.",
                socket.display()
            ));
        }
    };
    let Ok(mut to_host) = stream.try_clone() else {
        return refuse("could not split the connection to the host-side safety-prompt gate");
    };

    // Two directions, two threads, and the process ends when EITHER ends: the
    // host closing means there is no longer anyone to ask, and Claude Code
    // closing means the session is over. `std::io::copy` in both directions is
    // deliberate — a loop that looked at the bytes would be a loop that could
    // be made to decide something.
    let pump_up = std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let _ = std::io::copy(&mut stdin, &mut to_host);
        // Tell the host this side is done, so its `serve_stdio` loop returns
        // rather than waiting on a connection nobody will write to again.
        let _ = to_host.shutdown(std::net::Shutdown::Write);
    });

    let mut from_host = stream;
    let mut stdout = std::io::stdout().lock();
    let mut buffer = [0u8; 65536];
    let status = loop {
        match from_host.read(&mut buffer) {
            Ok(0) => break std::process::ExitCode::SUCCESS,
            Ok(n) => {
                if stdout.write_all(&buffer[..n]).is_err() || stdout.flush().is_err() {
                    // Claude Code closed its end; the session is over.
                    break std::process::ExitCode::SUCCESS;
                }
            }
            Err(error) => {
                return refuse(&format!(
                    "the connection to the host-side safety-prompt gate failed mid-session \
                     ({error}); no answer was relayed"
                ));
            }
        }
    };
    drop(pump_up);
    status
}

/// Report, on stderr, why this relay has nothing to relay, and exit non-zero.
///
/// `specs/Logging-Guidelines.md` § "CLI Output" sanctions stderr for an
/// initialization failure, and an MCP server's stderr is the channel its
/// client surfaces to whoever launched it — the only party that can fix a
/// missing socket.
#[cfg(unix)]
#[allow(clippy::disallowed_methods)] // operator-facing startup failure (see Logging-Guidelines)
fn refuse(reason: &str) -> std::process::ExitCode {
    eprintln!("ah safety permission-prompt relay: {reason}");
    std::process::ExitCode::from(2)
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    // The transport is a Unix socket, as the session's other endpoints are.
    // A Windows headless surface needs a named pipe and is not in this
    // initiative's scope (`specs/Agent-Safety-Prompts.md`: Windows has no
    // milestone, and S5 covers macOS).
    eprintln!(
        "ah safety permission-prompt relay: the host-side safety-prompt gate is reached over a \
         Unix socket, which this platform does not provide"
    );
    std::process::ExitCode::from(2)
}
