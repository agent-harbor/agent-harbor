// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a runner creates its session cgroup: the delegated systemd unit it
//! runs in (Agent Session Supervision §5, §9.2; milestone M4).
//!
//! A session cgroup ([`super::SessionContainer::with_cgroup`]) needs a parent
//! this user may give children, which under systemd is a unit started with
//! `Delegate=yes` (<https://systemd.io/CGROUP_DELEGATION/>). On Linux with a
//! user manager the runner is a transient service of its own
//! (`specs/Live-Upgrades.md` § Who starts the runner), started with
//! `Delegate=yes`; without one, or when the daemon forks the runner itself,
//! the runner is in the daemon's unit, which declares `Delegate=yes` too.
//!
//! The cgroup v2 "no internal processes" rule
//! (<https://docs.kernel.org/admin-guide/cgroup-v2.html#no-internal-process-constraint>)
//! decides the layout: a cgroup that enables the memory controller for its
//! children holds no process itself. So:
//!
//! ```text
//! <unit>/                     the delegated unit (holds no process)
//!   daemon/                   the daemon, when the unit is the daemon's
//!   <runner>/                 the runner's own subtree (holds no process),
//!                             or the unit itself when the unit is the runner's
//!     runner/                 the runner process
//!     <session cgroup>/       the session's executions
//! ```
//!
//! Delegation cannot be read from the cgroup tree: under a user manager every
//! cgroup of the user's units is owned by the user, delegated or not, and the
//! user manager sets no `user.delegate` attribute. So the unit's `Delegate`
//! property is asked of its manager (`systemctl show`), and a unit that does
//! not say `yes` is never written to: systemd may reorganize a cgroup tree it
//! was not asked to hand over.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::cgroup::own_cgroup_dir;
use crate::bounded_output::output_within;

/// The leaf the daemon moves itself into in its delegated unit.
pub const DAEMON_LEAF: &str = "daemon";

/// The leaf a runner moves itself into in its subtree.
pub const RUNNER_LEAF: &str = "runner";

/// How long one `systemctl show` may take.
const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(10);

/// The cgroup v2 mount point.
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// How a unit's `Delegate` property is read; the production reader asks the
/// unit's manager. A parameter so the layout logic can be exercised on a
/// delegated test scope with the same reader production uses.
pub trait DelegationReader {
    /// Whether the unit named `unit` (`foo.service`, `run-x.scope`) has
    /// `Delegate=yes`.
    ///
    /// # Errors
    ///
    /// Why it could not be told.
    fn delegated(&self, unit: &str) -> Result<bool, String>;
}

/// [`DelegationReader`] through `systemctl [--user] show --property=Delegate`:
/// the user manager for any user but root, the system manager for root. A
/// unit the asked manager does not know reads as `Delegate=no` (systemctl
/// reports a not-found unit's defaults), and a manager that cannot be reached
/// (no user manager, no `systemctl` on `PATH`) is an `Err`: either way nothing
/// is written to the cgroup tree.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemctlDelegation;

impl DelegationReader for SystemctlDelegation {
    fn delegated(&self, unit: &str) -> Result<bool, String> {
        let mut command = Command::new("systemctl");
        // SAFETY: getuid(2) cannot fail.
        if unsafe { libc::getuid() } != 0 {
            command.arg("--user");
        }
        command.args(["show", "--property=Delegate", "--value", "--", unit]);
        let output = output_within(command, SYSTEMCTL_TIMEOUT)
            .map_err(|error| format!("systemctl show {unit}: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "systemctl show {unit} failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim() == "yes")
    }
}

/// The unit cgroup `dir` is in: the nearest of `dir` and its ancestors under
/// the cgroup mount whose name is a service or scope unit's.
#[must_use]
pub fn enclosing_unit(dir: &Path) -> Option<(PathBuf, String)> {
    let mut current = Some(dir);
    while let Some(candidate) = current {
        if !candidate.starts_with(CGROUP_ROOT) || candidate == Path::new(CGROUP_ROOT) {
            return None;
        }
        if let Some(name) = candidate.file_name().and_then(|name| name.to_str()) {
            if name.ends_with(".service") || name.ends_with(".scope") {
                return Some((candidate.to_path_buf(), name.to_owned()));
            }
        }
        current = candidate.parent();
    }
    None
}

/// Create `dir` when it does not exist.
fn ensure_dir(dir: &Path) -> io::Result<()> {
    match fs::create_dir(dir) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        other => other,
    }
}

/// Move this process (every thread of it) into the cgroup `dir`.
fn move_self(dir: &Path) -> io::Result<()> {
    fs::write(dir.join("cgroup.procs"), "0")
}

/// Move every process left in `from` (a unit root of this runner's own)
/// into `to`. Best effort: a process that exits meanwhile is gone anyway, and
/// one that cannot be moved shows up as the memory controller's refusal.
fn move_rest(from: &Path, to: &Path) {
    let Ok(text) = fs::read_to_string(from.join("cgroup.procs")) else {
        return;
    };
    for pid in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let _ = fs::write(to.join("cgroup.procs"), pid);
    }
}

/// Enable the memory controller for `dir`'s children when `dir` offers it.
/// Best effort; `Err` says why it is not enabled.
fn enable_memory(dir: &Path) -> Result<(), String> {
    let offers = fs::read_to_string(dir.join("cgroup.controllers"))
        .map_err(|error| format!("{}: {error}", dir.display()))?
        .split_whitespace()
        .any(|name| name == "memory");
    if !offers {
        return Err(format!(
            "{} is not offered the memory controller",
            dir.display()
        ));
    }
    fs::write(dir.join("cgroup.subtree_control"), "+memory").map_err(|error| {
        let occupants = fs::read_to_string(dir.join("cgroup.procs")).unwrap_or_default();
        format!(
            "enabling memory under {}: {error} (processes in it: {:?})",
            dir.display(),
            occupants.split_whitespace().collect::<Vec<_>>()
        )
    })
}

/// The cgroup this runner creates session cgroups under, established by
/// [`establish_runner_parent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerParent {
    /// The parent of the session cgroups (holds no process).
    pub dir: PathBuf,
    /// The delegated unit it is in.
    pub unit: String,
    /// Why the memory controller is not enabled for the session cgroups,
    /// when it is not: they then have no `memory.events`, and no cgroup OOM
    /// evidence can be collected.
    pub memory_unavailable: Option<String>,
}

/// Establish this runner's subtree in its delegated unit (module docs) and
/// move the runner into its leaf. `name` names the subtree when the unit is
/// not the runner's own (the daemon's, or a test's scope); it must be a plain
/// directory name, unique to the runner, such as `ah-runner-<session id>`.
///
/// # Errors
///
/// Why no session cgroup can be had: no unit, a unit without
/// `Delegate=yes`, or a cgroup write refused. Nothing was moved then, except
/// when the move itself is what failed.
pub fn establish_runner_parent(
    name: &str,
    reader: &dyn DelegationReader,
) -> Result<RunnerParent, String> {
    let own = own_cgroup_dir().ok_or("this process is in no cgroup v2 directory")?;
    establish_runner_parent_from(&own, name, reader)
}

fn establish_runner_parent_from(
    own: &Path,
    name: &str,
    reader: &dyn DelegationReader,
) -> Result<RunnerParent, String> {
    let (unit_dir, unit) = enclosing_unit(own)
        .ok_or_else(|| format!("{} is in no systemd service or scope", own.display()))?;
    if !reader.delegated(&unit)? {
        return Err(format!(
            "the unit {unit} is not delegated (Delegate=yes), so this runner may not \
             create cgroups in it"
        ));
    }
    let is_plain = !name.is_empty()
        && name != "."
        && name != ".."
        && !name.starts_with("cgroup.")
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.@".contains(&byte));
    if !is_plain {
        return Err(format!("{name:?} is not a plain cgroup directory name"));
    }
    // The runner's own unit (it is the unit's process) is its subtree; in
    // another's unit it makes one beside the others.
    let dir = if own == unit_dir {
        unit_dir.clone()
    } else {
        let dir = unit_dir.join(name);
        ensure_dir(&dir).map_err(|error| format!("creating {}: {error}", dir.display()))?;
        dir
    };
    let leaf = dir.join(RUNNER_LEAF);
    ensure_dir(&leaf).map_err(|error| format!("creating {}: {error}", leaf.display()))?;
    move_self(&leaf)
        .map_err(|error| format!("moving this runner into {}: {error}", leaf.display()))?;
    if dir == unit_dir {
        // The runner's own unit: a helper the runner started before this
        // (it inherited the unit root) is the runner's too, and would keep
        // the unit from enabling the memory controller for its children.
        move_rest(&unit_dir, &leaf);
    }
    let mut memory_unavailable = None;
    if dir != unit_dir {
        if let Err(reason) = enable_memory(&unit_dir) {
            memory_unavailable = Some(reason);
        }
    }
    if memory_unavailable.is_none() {
        if let Err(reason) = enable_memory(&dir) {
            memory_unavailable = Some(reason);
        }
    }
    Ok(RunnerParent {
        dir,
        unit,
        memory_unavailable,
    })
}

/// For the daemon: when it is the process of a delegated unit, move it into
/// the unit's [`DAEMON_LEAF`], so the unit holds no process and a runner the
/// daemon forks can make its subtree beside it with the memory controller.
/// `Ok(None)` when the daemon is not at the root of a delegated unit (no
/// unit, not delegated, or already in a leaf); nothing is moved then.
///
/// # Errors
///
/// The unit is delegated but the leaf cannot be made or entered.
pub fn enter_daemon_leaf(reader: &dyn DelegationReader) -> Result<Option<PathBuf>, String> {
    let Some(own) = own_cgroup_dir() else {
        return Ok(None);
    };
    let Some((unit_dir, unit)) = enclosing_unit(&own) else {
        return Ok(None);
    };
    if own != unit_dir || !reader.delegated(&unit)? {
        return Ok(None);
    }
    let leaf = unit_dir.join(DAEMON_LEAF);
    ensure_dir(&leaf).map_err(|error| format!("creating {}: {error}", leaf.display()))?;
    move_self(&leaf)
        .map_err(|error| format!("moving the daemon into {}: {error}", leaf.display()))?;
    Ok(Some(leaf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_enclosing_unit_is_the_nearest_service_or_scope() {
        let base = "/sys/fs/cgroup/user.slice/user-1.slice/user@1.service/app.slice";
        assert_eq!(
            enclosing_unit(Path::new(&format!("{base}/ah-runner-s-1.service/runner"))),
            Some((
                PathBuf::from(format!("{base}/ah-runner-s-1.service")),
                "ah-runner-s-1.service".to_owned()
            ))
        );
        assert_eq!(
            enclosing_unit(Path::new(&format!("{base}/run-p1.scope"))).map(|(_, unit)| unit),
            Some("run-p1.scope".to_owned())
        );
        // user@1.service is the user manager's own unit, which a cgroup of
        // app.slice is not directly in: the walk stops at the first unit.
        assert_eq!(
            enclosing_unit(Path::new(base)).map(|(_, unit)| unit),
            Some("user@1.service".to_owned())
        );
        assert_eq!(enclosing_unit(Path::new("/tmp/x.service")), None);
        assert_eq!(enclosing_unit(Path::new("/sys/fs/cgroup")), None);
    }

    /// The libtest name of [`a_runner_makes_its_subtree_in_a_delegated_unit`].
    const SUBTREE: &str =
        "linux::delegation::tests::a_runner_makes_its_subtree_in_a_delegated_unit";

    /// In a real delegated scope (`contract::linux::isolated`, whose body
    /// runs in the scope's `supervisor` leaf, as a runner forked by the
    /// daemon runs in the daemon's leaf), the runner makes its subtree beside
    /// that leaf, moves into the subtree's `runner` leaf, and a session
    /// cgroup created under the subtree has `memory.events`. The manager is
    /// asked for real (`systemctl --user show`).
    #[test]
    fn a_runner_makes_its_subtree_in_a_delegated_unit() {
        use crate::contract::TestLog;
        use crate::contract::linux::{Isolation, isolated};
        let Some(env) = isolated(SUBTREE, Isolation::DelegatedScope) else {
            return;
        };
        let mut log = TestLog::new("a_runner_makes_its_subtree_in_a_delegated_unit").expect("log");
        let parent =
            establish_runner_parent("ah-runner-test", &SystemctlDelegation).expect("subtree");
        log.record(format!("parent: {parent:?}"));
        assert_eq!(parent.dir, env.delegated_root.join("ah-runner-test"));
        assert_eq!(parent.memory_unavailable, None);
        assert_eq!(
            own_cgroup_dir(),
            Some(parent.dir.join(RUNNER_LEAF)),
            "the runner is not in its leaf"
        );
        let session = crate::linux::SessionContainer::with_cgroup(&parent.dir, "session")
            .expect("session cgroup");
        assert!(
            session.memory_events_available(),
            "the session cgroup has no memory.events"
        );
        // Not at the root of a unit any more: the daemon's move does nothing.
        assert_eq!(enter_daemon_leaf(&SystemctlDelegation), Ok(None));
        session.remove().expect("remove");
    }

    struct Answer(Result<bool, String>);
    impl DelegationReader for Answer {
        fn delegated(&self, _unit: &str) -> Result<bool, String> {
            self.0.clone()
        }
    }

    /// A unit that is not delegated is never written to. (`Answer` stands
    /// in for the manager's reply: the refusal must happen before any
    /// cgroup file is touched, which a real undelegated unit could not show
    /// without writing to it.)
    #[test]
    fn an_undelegated_unit_is_refused_before_any_write() {
        let own = Path::new("/sys/fs/cgroup/user.slice/x.service/no-such-leaf");
        let refused = establish_runner_parent_from(own, "ah-runner-s", &Answer(Ok(false)));
        assert!(
            refused.as_ref().is_err_and(|reason| reason.contains("not delegated")),
            "{refused:?}"
        );
        assert!(!Path::new("/sys/fs/cgroup/user.slice/x.service/ah-runner-s").exists());
    }
}
