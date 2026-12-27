// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device relay's own descriptor limit (`specs/Remote-LLM-Proxy-Launch.md`
//! § "Transient failures while the agent runs", decision Q115).
//!
//! Every tunnel holds two sockets in the relay (the agent's and the proxy's),
//! and an agent that opens many connections at once can hold dozens of
//! tunnels. macOS starts a process with a soft limit of 256 descriptors
//! (`ulimit -n`; the hard limit is unlimited), which a burst of tunnels can
//! reach, and the relay then fails its own `socket()` with `EMFILE`. So the
//! relay raises its soft limit at start towards the hard limit, to at most
//! [`RELAY_NOFILE_TARGET`]: macOS refuses a soft limit above `OPEN_MAX`
//! (10240) even when the hard limit is unlimited (`setrlimit(2)`,
//! <https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/setrlimit.2.html>).
//! The agent it starts gets the limit the relay was started with
//! ([`restore_in_child`]), so the relay changes nothing the agent sees.
//!
//! A full *system* file table (`ENFILE`) is not helped by this; the dial
//! treats both as transient (decision Q115).

/// The soft limit the relay raises its own to, when the hard limit allows.
pub const RELAY_NOFILE_TARGET: u64 = 10240;

/// A descriptor limit (`RLIMIT_NOFILE`): soft and hard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NofileLimit {
    /// The soft limit.
    pub soft: u64,
    /// The hard limit (`u64::MAX` for unlimited).
    pub hard: u64,
}

/// This process's descriptor limit.
#[cfg(unix)]
// `rlim_t` is `u64` on the platforms CI builds, but not on every Unix.
#[allow(clippy::unnecessary_cast)]
pub fn current() -> std::io::Result<NofileLimit> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` writes the limit to the struct it is given.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(NofileLimit {
        soft: limit.rlim_cur as u64,
        hard: limit.rlim_max as u64,
    })
}

/// Set this process's descriptor limit.
#[cfg(unix)]
pub(crate) fn set(limit: NofileLimit) -> std::io::Result<()> {
    let limit = libc::rlimit {
        rlim_cur: limit.soft as libc::rlim_t,
        rlim_max: limit.hard as libc::rlim_t,
    };
    // SAFETY: `setrlimit` only reads the struct it is given.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Raise this process's soft limit to the hard limit, at most
/// [`RELAY_NOFILE_TARGET`], and return the limit it had, or `None` when it
/// was already that high (module documentation). The hard limit is never
/// changed.
#[cfg(unix)]
pub fn raise_soft_limit() -> std::io::Result<Option<NofileLimit>> {
    raise_soft_limit_to(RELAY_NOFILE_TARGET)
}

/// [`raise_soft_limit`] with another target: to `wanted`, or to the hard
/// limit when that is lower.
#[cfg(unix)]
pub fn raise_soft_limit_to(wanted: u64) -> std::io::Result<Option<NofileLimit>> {
    let previous = current()?;
    let target = previous.hard.min(wanted);
    if previous.soft >= target {
        return Ok(None);
    }
    set(NofileLimit {
        soft: target,
        hard: previous.hard,
    })?;
    Ok(Some(previous))
}

/// Start `command`'s process with `previous`, the limit the relay had before
/// [`raise_soft_limit`], so the agent's limit is the one it would have had
/// without the relay.
#[cfg(unix)]
pub fn restore_in_child(command: &mut tokio::process::Command, previous: NofileLimit) {
    let limit = libc::rlimit {
        rlim_cur: previous.soft as libc::rlim_t,
        rlim_max: previous.hard as libc::rlim_t,
    };
    // SAFETY: the closure runs in the forked child before `exec`, where only
    // async-signal-safe calls are allowed; `setrlimit` is one (POSIX
    // `signal-safety(7)`), and nothing is allocated.
    unsafe {
        command.pre_exec(move || {
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// The relay raises its soft limit (from macOS's 256, here set by the
    /// test) and its agent still starts with 256. The test changes its
    /// process's limit, so it runs in a process of its own
    /// ([`crate::remote::test_process::isolated`]).
    #[test]
    fn the_relay_raises_its_limit_and_its_agent_keeps_the_original() {
        if !crate::remote::test_process::isolated(
            module_path!(),
            "the_relay_raises_its_limit_and_its_agent_keeps_the_original",
        ) {
            return;
        }
        let start = current().expect("limit");
        assert!(start.hard >= 256, "{start:?}");
        set(NofileLimit {
            soft: 256,
            hard: start.hard,
        })
        .expect("lower");
        let previous = raise_soft_limit().expect("raise").expect("it was lower");
        assert_eq!(previous.soft, 256);
        let raised = current().expect("limit");
        assert_eq!(raised.soft, start.hard.min(RELAY_NOFILE_TARGET));
        assert_eq!(raised.hard, start.hard, "the hard limit is unchanged");
        assert_eq!(raise_soft_limit().expect("again"), None, "already raised");

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let child_limit = |restore: bool| {
            runtime.block_on(async {
                let mut command = tokio::process::Command::new("sh");
                command.args(["-c", "ulimit -n"]);
                if restore {
                    restore_in_child(&mut command, previous);
                }
                let output = command.output().await.expect("sh");
                assert!(output.status.success(), "{output:?}");
                String::from_utf8_lossy(&output.stdout).trim().to_string()
            })
        };
        assert_eq!(child_limit(true), "256", "the agent keeps the original");
        assert_eq!(
            child_limit(false),
            raised.soft.to_string(),
            "without the restore it would inherit the relay's"
        );
    }
}
