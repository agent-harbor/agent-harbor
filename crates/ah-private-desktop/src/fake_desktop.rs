// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fake operator desktop a test hands to a run, and the scan that proves
//! the run passed none of it on.
//!
//! The test gives the program under test `DISPLAY` and `WAYLAND_DISPLAY`
//! naming no server, a `DBUS_SESSION_BUS_ADDRESS` and an
//! `XDG_RUNTIME_DIR/bus` that are real listening sockets the test owns, and a
//! sentinel `HOME`. While the run lasts it reads the environment of every
//! process the program starts (`/proc/<pid>/environ`) and requires that none
//! of them carries any of those values; afterwards it requires that nothing
//! connected to either fake bus and that the sentinel directories hold
//! nothing new. A program that passed the operator's desktop on fails the
//! first check even where it would never use it.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The operator desktop a test pretends to have.
#[derive(Debug)]
pub struct FakeDesktop {
    home: PathBuf,
    runtime: PathBuf,
    /// The variable a program sets once it has re-executed into its isolated
    /// environment (see [`crate::isolation::reexec_isolated`]).
    marker: String,
    /// `DBUS_SESSION_BUS_ADDRESS`'s socket and `$XDG_RUNTIME_DIR/bus`.
    buses: Vec<(PathBuf, UnixListener)>,
}

impl FakeDesktop {
    /// The fake X display.
    pub const DISPLAY: &str = ":4242";
    /// The fake Wayland display.
    pub const WAYLAND_DISPLAY: &str = "ah-private-desktop-fake-wayland";

    /// A fake desktop under `dir`, for a program that marks its isolated
    /// re-execution with `marker`.
    pub fn new(dir: &Path, marker: &str) -> std::io::Result<Self> {
        let home = dir.join("sentinel-home");
        let runtime = dir.join("sentinel-runtime");
        std::fs::create_dir(&home)?;
        std::fs::create_dir(&runtime)?;
        let mut buses = Vec::new();
        for path in [dir.join("sentinel-bus"), runtime.join("bus")] {
            let listener = UnixListener::bind(&path)?;
            listener.set_nonblocking(true)?;
            buses.push((path, listener));
        }
        Ok(Self {
            home,
            runtime,
            marker: marker.to_string(),
            buses,
        })
    }

    /// The sentinel home.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// The sentinel runtime directory.
    pub fn runtime(&self) -> &Path {
        &self.runtime
    }

    /// Give `command` the fake desktop (and no isolation marker).
    pub fn apply(&self, command: &mut Command) {
        command
            .env("DISPLAY", Self::DISPLAY)
            .env("WAYLAND_DISPLAY", Self::WAYLAND_DISPLAY)
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", self.buses[0].0.display()),
            )
            .env(
                "AT_SPI_BUS_ADDRESS",
                format!("unix:path={}", self.buses[0].0.display()),
            )
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("HOME", &self.home)
            .env_remove(&self.marker);
    }

    /// The fake-desktop variables in one `environ` block.
    pub fn leaks(&self, environ: &[u8]) -> Vec<String> {
        let bus = self.buses[0].0.display().to_string();
        let runtime = self.runtime.display().to_string();
        let home = self.home.display().to_string();
        environ
            .split(|b| *b == 0)
            .filter_map(|var| std::str::from_utf8(var).ok())
            .filter(|var| {
                *var == format!("DISPLAY={}", Self::DISPLAY)
                    || *var == format!("WAYLAND_DISPLAY={}", Self::WAYLAND_DISPLAY)
                    || var.contains(&bus)
                    || var.contains(&runtime)
                    || var.contains(&home)
            })
            .map(str::to_string)
            .collect()
    }

    /// Every process under `root` whose environment carries the fake
    /// desktop, as `pid comm: VAR=value`. The root itself is skipped until it
    /// has re-executed into its isolated environment, since it starts with
    /// the fake desktop by construction.
    pub fn scan(&self, root: i32) -> BTreeSet<String> {
        let parents: Vec<(i32, i32)> = std::fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<i32>().ok())
            .filter_map(|pid| {
                let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                Some((pid, parent_of(&stat)?))
            })
            .collect();
        let marker = format!("{}=1", self.marker);
        let mut found = BTreeSet::new();
        for pid in descendants(&[root], &parents) {
            let Ok(environ) = std::fs::read(format!("/proc/{pid}/environ")) else {
                continue;
            };
            let isolated = environ.split(|b| *b == 0).any(|v| v == marker.as_bytes());
            if pid == root && !isolated {
                continue;
            }
            let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
            for leak in self.leaks(&environ) {
                found.insert(format!("{pid} {}: {leak}", comm.trim()));
            }
        }
        found
    }

    /// The fake buses that something connected to.
    pub fn connected_buses(&self) -> Vec<PathBuf> {
        self.buses
            .iter()
            .filter(|(_, l)| l.accept().is_ok())
            .map(|(p, _)| p.clone())
            .collect()
    }

    /// What appeared in the sentinel directories besides the fake bus: the
    /// operator's home and runtime directory must stay untouched.
    pub fn written(&self) -> Vec<PathBuf> {
        let bus = self.runtime.join("bus");
        [&self.home, &self.runtime]
            .into_iter()
            .flat_map(|dir| std::fs::read_dir(dir).into_iter().flatten())
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| *p != bus)
            .collect()
    }
}

/// The parent pid in one `/proc/<pid>/stat` line (field 4, after the
/// parenthesised command name, which may itself contain spaces and `)`).
pub fn parent_of(stat: &str) -> Option<i32> {
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// Every process under `roots` (inclusive), from `(pid, ppid)` pairs.
pub fn descendants(roots: &[i32], parents: &[(i32, i32)]) -> BTreeSet<i32> {
    let mut children: BTreeMap<i32, Vec<i32>> = BTreeMap::new();
    for (pid, ppid) in parents {
        children.entry(*ppid).or_default().push(*pid);
    }
    let alive: BTreeSet<i32> = parents.iter().map(|(p, _)| *p).collect();
    let mut out = BTreeSet::new();
    let mut stack: Vec<i32> = roots.iter().copied().filter(|r| alive.contains(r)).collect();
    while let Some(pid) = stack.pop() {
        if out.insert(pid) {
            if let Some(kids) = children.get(&pid) {
                stack.extend(kids);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_lines_with_odd_command_names_parse() {
        assert_eq!(parent_of("42 (a b) c) S 7 1 1 0"), Some(7));
        assert_eq!(parent_of("42 (sh) S 1 1 1"), Some(1));
        assert_eq!(parent_of("garbage"), None);
    }

    #[test]
    fn descendants_follow_the_parent_links_only() {
        let parents = [(1, 0), (10, 1), (11, 10), (12, 11), (20, 1)];
        assert_eq!(descendants(&[10], &parents), BTreeSet::from([10, 11, 12]));
        assert!(descendants(&[99], &parents).is_empty());
    }

    #[test]
    fn leaks_name_every_fake_value_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let desktop = FakeDesktop::new(dir.path(), "AH_TEST_ISOLATED").unwrap();
        let environ = format!(
            "DISPLAY=:4242\0DISPLAY=:0\0HOME={}\0XDG_RUNTIME_DIR={}\0PATH=/bin\0",
            desktop.home().display(),
            desktop.runtime().display()
        );
        let leaks = desktop.leaks(environ.as_bytes());
        assert_eq!(leaks.len(), 3, "{leaks:?}");
        assert!(desktop.written().is_empty());
        assert!(desktop.connected_buses().is_empty());
        std::os::unix::net::UnixStream::connect(desktop.runtime().join("bus")).unwrap();
        assert_eq!(desktop.connected_buses().len(), 1);
    }
}
