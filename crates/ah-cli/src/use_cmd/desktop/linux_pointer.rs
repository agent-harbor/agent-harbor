// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Protocol-backed pointer injection for Agent Harbor managed Sway sessions.

use std::ffi::OsString;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::Duration;

use ah_automation_sessions::Entity;
use anyhow::{Context, Result};
use serde_json::Value;
use wait_timeout::ChildExt;

const WLRCTL: &str = "wlrctl";
const MAX_AXIS_DELTA: i64 = 8_388_607;
const INPUT_COMMAND_TIMEOUT: Duration = Duration::from_secs(2);

/// A managed Wayland display and its single active output coordinate space.
#[derive(Clone, Debug)]
pub(crate) struct ManagedPointerTarget {
    session_id: String,
    runtime_dir: PathBuf,
    display_name: OsString,
    sway_socket: PathBuf,
    output_x: i64,
    output_y: i64,
    width: u32,
    height: u32,
}

impl ManagedPointerTarget {
    /// Discover a managed Sway target. Non-managed Appium sessions return
    /// `None`; malformed managed metadata is a hard error rather than a reason
    /// to fall back to Appium's known false-success pointer implementation.
    pub(crate) fn discover(entity: &Entity) -> Result<Option<Self>> {
        let Some(sway_socket) = super::session::sway_ipc_socket_for_entity(entity) else {
            return Ok(None);
        };
        let metadata = super::session::load_metadata(&entity.id)?.ok_or_else(|| {
            anyhow::anyhow!("managed Sway session {} has no desktop metadata", entity.id)
        })?;
        // One classification rule for the whole desktop module — see
        // [`SessionDisplay::from_session_handle`](super::session::SessionDisplay::from_session_handle).
        // `metadata` comes from `load_metadata`, so a handle whose display is
        // provably gone has already been reduced to the no-display sentinel and
        // arrives here as `None`: this refuses by name instead of reporting a
        // sentinel as a malformed path, and instead of driving a pointer at a
        // compositor that is not there.
        let display_path = match super::session::SessionDisplay::from_session_handle(
            &metadata.display_handle,
        ) {
            Some(super::session::SessionDisplay::Wayland(socket)) => PathBuf::from(socket),
            Some(super::session::SessionDisplay::X11(display)) => anyhow::bail!(
                "managed Sway session {} records an X display ({display}), not a Wayland socket",
                entity.id
            ),
            None => anyhow::bail!(
                "managed Sway session {} has no live Wayland display",
                entity.id
            ),
        };
        if !display_path.is_absolute() {
            anyhow::bail!(
                "managed Sway session {} has a non-absolute Wayland display handle: {}",
                entity.id,
                display_path.display()
            );
        }
        let runtime_dir = display_path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "managed Sway session {} has no Wayland runtime directory",
                    entity.id
                )
            })?;
        let display_name = display_path.file_name().map(OsString::from).ok_or_else(|| {
            anyhow::anyhow!(
                "managed Sway session {} has no Wayland display socket name",
                entity.id
            )
        })?;
        let output = active_output_geometry(entity, &sway_socket)?;

        Ok(Some(Self {
            session_id: entity.id.clone(),
            runtime_dir,
            display_name,
            sway_socket,
            output_x: output.x,
            output_y: output.y,
            width: output.width,
            height: output.height,
        }))
    }

    pub(crate) fn probe(&self) -> Result<()> {
        self.run("probe", &["pointer".into(), "probe".into()])
    }

    pub(crate) fn click(
        &self,
        x: f64,
        y: f64,
        button: &str,
        count: u32,
        modifiers: Option<&str>,
    ) -> Result<()> {
        let (x, y) = self.coordinates(x, y)?;
        if count != 1 && count != 2 {
            anyhow::bail!("managed pointer click count must be 1 or 2, got {count}");
        }
        let mut args = vec![
            "pointer".to_string(),
            "click-at".to_string(),
            x.to_string(),
            y.to_string(),
            self.width.to_string(),
            self.height.to_string(),
            button.to_string(),
            count.to_string(),
        ];
        if let Some(modifiers) = modifiers {
            args.push(normalize_modifiers(modifiers)?);
        }
        self.run("click", &args)
    }

    pub(crate) fn scroll(&self, x: f64, y: f64, delta_x: i64, delta_y: i64) -> Result<()> {
        let (x, y) = self.coordinates(x, y)?;
        validate_axis_delta("horizontal", delta_x)?;
        validate_axis_delta("vertical", delta_y)?;
        if delta_x == 0 && delta_y == 0 {
            anyhow::bail!("managed pointer scroll delta cannot be zero");
        }
        self.run(
            "scroll",
            &[
                "pointer".into(),
                "scroll-at".into(),
                x.to_string(),
                y.to_string(),
                self.width.to_string(),
                self.height.to_string(),
                delta_y.to_string(),
                delta_x.to_string(),
            ],
        )
    }

    pub(crate) fn drag(&self, from: (f64, f64), to: (f64, f64)) -> Result<()> {
        let from = self.coordinates(from.0, from.1)?;
        let to = self.coordinates(to.0, to.1)?;
        self.run(
            "drag",
            &[
                "pointer".into(),
                "drag".into(),
                from.0.to_string(),
                from.1.to_string(),
                to.0.to_string(),
                to.1.to_string(),
                self.width.to_string(),
                self.height.to_string(),
            ],
        )
    }

    fn coordinates(&self, x: f64, y: f64) -> Result<(u32, u32)> {
        Ok((
            validate_coordinate("x", x, self.width)?,
            validate_coordinate("y", y, self.height)?,
        ))
    }

    /// Translate an AT-SPI window-relative element center into this output's
    /// local coordinate space. Sway is authoritative for the top-level origin;
    /// Wayland clients cannot discover global window positions themselves.
    pub(crate) fn element_center(
        &self,
        rect: super::tree::appium_client::ElementRect,
    ) -> Result<(f64, f64)> {
        let process_id = rect.managed_process_id.ok_or_else(|| {
            anyhow::anyhow!("WebDriver did not return the managed element process ID")
        })?;
        let window_name = rect.managed_window_name.as_deref().unwrap_or_default();
        let (window_x, window_y) = self.window_origin(process_id, window_name)?;
        rect.managed_output_center((window_x, window_y))
    }

    fn window_origin(&self, process_id: u32, window_name: &str) -> Result<(f64, f64)> {
        let mut command = Command::new("swaymsg");
        command.arg("-s").arg(&self.sway_socket).args(["-t", "get_tree"]);
        let output = command_output_with_timeout(
            command,
            &format!(
                "query managed Sway tree through {}",
                self.sway_socket.display()
            ),
        )?;
        if !output.status.success() {
            anyhow::bail!(
                "managed Sway tree inspection for session {} exited with {}: {}",
                self.session_id,
                output.status,
                command_output(&output)
            );
        }
        let tree: Value = serde_json::from_slice(&output.stdout).with_context(|| {
            format!(
                "parse managed Sway tree inspection for session {} from {}",
                self.session_id,
                self.sway_socket.display()
            )
        })?;
        let mut candidates = Vec::new();
        collect_sway_windows(&tree, process_id, &mut candidates)?;
        let candidate = select_sway_window(&self.session_id, process_id, window_name, &candidates)?;
        if !candidate.visible {
            anyhow::bail!(
                "managed Sway window for process {process_id} is not visible in session {}",
                self.session_id
            );
        }
        let x = candidate.x.checked_sub(self.output_x).ok_or_else(|| {
            anyhow::anyhow!("managed Sway window x coordinate overflow for process {process_id}")
        })?;
        let y = candidate.y.checked_sub(self.output_y).ok_or_else(|| {
            anyhow::anyhow!("managed Sway window y coordinate overflow for process {process_id}")
        })?;
        Ok((x as f64, y as f64))
    }

    fn run(&self, operation: &str, args: &[String]) -> Result<()> {
        let mut command = Command::new(WLRCTL);
        command
            .args(args)
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("WAYLAND_DISPLAY", &self.display_name)
            .env("XDG_SESSION_TYPE", "wayland")
            .env_remove("DISPLAY");
        let output = command_output_with_timeout(
            command,
            &format!(
                "execute Nix-managed {WLRCTL} for managed desktop session {}",
                self.session_id
            ),
        )?;
        ensure_success(operation, &self.session_id, &output)
    }
}

#[derive(Clone, Copy, Debug)]
struct OutputGeometry {
    x: i64,
    y: i64,
    width: u32,
    height: u32,
}

fn active_output_geometry(
    entity: &Entity,
    sway_socket: &std::path::Path,
) -> Result<OutputGeometry> {
    let mut command = Command::new("swaymsg");
    command.arg("-s").arg(sway_socket).args(["-t", "get_outputs"]);
    let output = command_output_with_timeout(
        command,
        &format!(
            "query managed Sway outputs through {}",
            sway_socket.display()
        ),
    )?;
    if !output.status.success() {
        anyhow::bail!(
            "managed Sway output inspection for session {} exited with {}: {}",
            entity.id,
            output.status,
            command_output(&output)
        );
    }

    let outputs: Value = serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "parse managed Sway output inspection for session {} from {}",
            entity.id,
            sway_socket.display()
        )
    })?;
    let outputs = outputs.as_array().ok_or_else(|| {
        anyhow::anyhow!(
            "managed Sway output inspection for session {} did not return an array",
            entity.id
        )
    })?;
    let mut active = outputs.iter().filter(|output| {
        output.get("active").and_then(Value::as_bool) == Some(true) && output.get("rect").is_some()
    });
    let selected = active.next().ok_or_else(|| {
        anyhow::anyhow!("managed Sway session {} has no active output", entity.id)
    })?;
    if active.next().is_some() {
        anyhow::bail!(
            "managed Sway session {} has multiple active outputs; pointer output selection is ambiguous",
            entity.id
        );
    }
    let rect = selected.get("rect").and_then(Value::as_object).ok_or_else(|| {
        anyhow::anyhow!(
            "managed Sway session {} active output has no logical rectangle",
            entity.id
        )
    })?;
    Ok(OutputGeometry {
        x: output_coordinate(entity, rect.get("x"), "x")?,
        y: output_coordinate(entity, rect.get("y"), "y")?,
        width: output_dimension(entity, rect.get("width"), "width")?,
        height: output_dimension(entity, rect.get("height"), "height")?,
    })
}

fn output_coordinate(entity: &Entity, value: Option<&Value>, name: &str) -> Result<i64> {
    value.and_then(Value::as_i64).ok_or_else(|| {
        anyhow::anyhow!(
            "managed Sway session {} active output has no integer {name}",
            entity.id
        )
    })
}

fn output_dimension(entity: &Entity, value: Option<&Value>, name: &str) -> Result<u32> {
    let value = value.and_then(Value::as_u64).ok_or_else(|| {
        anyhow::anyhow!(
            "managed Sway session {} active output has no numeric {name}",
            entity.id
        )
    })?;
    u32::try_from(value).ok().filter(|value| *value > 0).ok_or_else(|| {
        anyhow::anyhow!(
            "managed Sway session {} active output has invalid {name} {value}",
            entity.id
        )
    })
}

fn validate_coordinate(axis: &str, value: f64, extent: u32) -> Result<u32> {
    if !value.is_finite() {
        anyhow::bail!("managed pointer {axis} coordinate must be finite, got {value}");
    }
    if value < 0.0 || value >= f64::from(extent) {
        anyhow::bail!(
            "managed pointer {axis} coordinate {value} is outside 0..{}",
            extent - 1
        );
    }
    // Coordinates describe positions in the continuous output space. Flooring
    // maps every in-bounds position to its containing pixel, including centers
    // in the final pixel, without admitting a negative fraction as pixel zero.
    Ok(value.floor() as u32)
}

fn validate_axis_delta(axis: &str, value: i64) -> Result<()> {
    if !(-MAX_AXIS_DELTA..=MAX_AXIS_DELTA).contains(&value) {
        anyhow::bail!("managed pointer {axis} scroll delta {value} exceeds the supported range");
    }
    Ok(())
}

#[derive(Debug)]
struct SwayWindow {
    name: String,
    visible: bool,
    x: i64,
    y: i64,
}

fn collect_sway_windows(
    node: &Value,
    process_id: u32,
    windows: &mut Vec<SwayWindow>,
) -> Result<()> {
    if node.get("pid").and_then(Value::as_u64) == Some(u64::from(process_id)) {
        let rect = node.get("rect").and_then(Value::as_object).ok_or_else(|| {
            anyhow::anyhow!("managed Sway window for process {process_id} has no rectangle")
        })?;
        let window_rect = node.get("window_rect").and_then(Value::as_object).ok_or_else(|| {
            anyhow::anyhow!("managed Sway window for process {process_id} has no content rectangle")
        })?;
        let coordinate = |object: &serde_json::Map<String, Value>, field: &str| {
            object.get(field).and_then(Value::as_i64).ok_or_else(|| {
                anyhow::anyhow!(
                    "managed Sway window for process {process_id} has no integer {field}"
                )
            })
        };
        let x = coordinate(rect, "x")?
            .checked_add(coordinate(window_rect, "x")?)
            .ok_or_else(|| anyhow::anyhow!("managed Sway window x coordinate overflow"))?;
        let y = coordinate(rect, "y")?
            .checked_add(coordinate(window_rect, "y")?)
            .ok_or_else(|| anyhow::anyhow!("managed Sway window y coordinate overflow"))?;
        windows.push(SwayWindow {
            name: node.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
            visible: node.get("visible").and_then(Value::as_bool) == Some(true),
            x,
            y,
        });
    }

    for key in ["nodes", "floating_nodes"] {
        if let Some(children) = node.get(key).and_then(Value::as_array) {
            for child in children {
                collect_sway_windows(child, process_id, windows)?;
            }
        }
    }
    Ok(())
}

fn select_sway_window<'a>(
    session_id: &str,
    process_id: u32,
    window_name: &str,
    candidates: &'a [SwayWindow],
) -> Result<&'a SwayWindow> {
    if candidates.len() == 1 {
        return Ok(&candidates[0]);
    }
    if !window_name.is_empty() {
        let mut named = candidates.iter().filter(|candidate| candidate.name == window_name);
        if let Some(candidate) = named.next() {
            if named.next().is_none() {
                return Ok(candidate);
            }
        }
    }
    anyhow::bail!(
        "managed Sway session {session_id} has {} windows for AT-SPI process {process_id}; window name {window_name:?} did not identify exactly one",
        candidates.len()
    )
}

fn normalize_modifiers(modifiers: &str) -> Result<String> {
    let mut normalized = Vec::new();
    for modifier in modifiers.split('+').map(str::trim) {
        let modifier = match modifier.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "CTRL",
            "shift" => "SHIFT",
            "alt" | "option" => "ALT",
            "meta" | "command" | "cmd" | "super" | "win" | "logo" => "SUPER",
            "" => anyhow::bail!("managed pointer modifiers contain an empty key"),
            other => anyhow::bail!("unsupported managed pointer modifier: {other}"),
        };
        if !normalized.contains(&modifier) {
            normalized.push(modifier);
        }
    }
    if normalized.is_empty() {
        anyhow::bail!("managed pointer modifiers cannot be empty");
    }
    Ok(normalized.join(","))
}

fn ensure_success(operation: &str, session_id: &str, output: &Output) -> Result<()> {
    if output.status.success() {
        return Ok(());
    }
    anyhow::bail!(
        "{WLRCTL} {operation} failed for managed desktop session {session_id} with {}: {}",
        output.status,
        command_output(output)
    )
}

/// Run a direct input helper with bounded waiting and concurrent pipe drains.
/// The managed helpers do not spawn descendants, so killing the timed-out
/// process is sufficient to close both pipes and reap all owned resources.
pub(crate) fn command_output_with_timeout(mut command: Command, label: &str) -> Result<Output> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let rendered = format!("{command:?}");
    let mut child = command.spawn().with_context(|| format!("{label}: {rendered}"))?;
    let stdout = child.stdout.take().context("capture managed input helper stdout")?;
    let stderr = child.stderr.take().context("capture managed input helper stderr")?;
    let stdout_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut stdout = stdout;
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let stderr_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut stderr = stderr;
        stderr.read_to_end(&mut bytes).map(|_| bytes)
    });

    let wait_result = match child.wait_timeout(INPUT_COMMAND_TIMEOUT) {
        Ok(result) => result,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            return Err(error).with_context(|| format!("wait for {label}"));
        }
    };
    let timed_out = wait_result.is_none();
    let status = match wait_result {
        Some(status) => status,
        None => {
            let _ = child.kill();
            child.wait().with_context(|| format!("reap timed-out {label}"))?
        }
    };
    let stdout = stdout_reader
        .join()
        .map_err(|_| anyhow::anyhow!("stdout reader panicked for {label}"))?
        .with_context(|| format!("read stdout from {label}"))?;
    let stderr = stderr_reader
        .join()
        .map_err(|_| anyhow::anyhow!("stderr reader panicked for {label}"))?
        .with_context(|| format!("read stderr from {label}"))?;
    let output = Output {
        status,
        stdout,
        stderr,
    };
    if timed_out {
        anyhow::bail!(
            "{label} timed out after {:?}: {}",
            INPUT_COMMAND_TIMEOUT,
            command_output(&output)
        );
    }
    Ok(output)
}

fn command_output(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = stdout.trim();
    let stderr = stderr.trim();
    match (stdout.is_empty(), stderr.is_empty()) {
        (true, true) => "no subprocess diagnostics".to_string(),
        (false, true) => format!("stdout: {stdout}"),
        (true, false) => format!("stderr: {stderr}"),
        (false, false) => format!("stdout: {stdout}; stderr: {stderr}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static LOG_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn test_log(test_name: &str, diagnostics: &str) -> PathBuf {
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-logs")
            .join("linux-pointer");
        fs::create_dir_all(&log_dir).expect("create Linux pointer test log directory");
        let ordinal = LOG_COUNTER.fetch_add(1, Ordering::SeqCst);
        let log_path = log_dir.join(format!("{test_name}-{}-{ordinal}.log", std::process::id()));
        fs::write(&log_path, diagnostics).expect("write Linux pointer test log");
        log_path
    }

    fn log_context(log_path: &Path) -> String {
        format!(
            "log={} size={} bytes",
            log_path.display(),
            fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or(0)
        )
    }

    #[test]
    #[serial_test::parallel(env)]
    fn modifier_normalization_is_strict_and_deduplicated() {
        let normalized = normalize_modifiers("control+SHIFT+ctrl");
        let unsupported = normalize_modifiers("ctrl+hyper");
        let empty = normalize_modifiers("");
        let log = test_log(
            "modifier_normalization_is_strict_and_deduplicated",
            &format!("normalized={normalized:?}\nunsupported={unsupported:?}\nempty={empty:?}\n"),
        );
        assert_eq!(normalized.unwrap(), "CTRL,SHIFT", "{}", log_context(&log));
        assert!(unsupported.is_err(), "{}", log_context(&log));
        assert!(empty.is_err(), "{}", log_context(&log));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn coordinates_must_be_finite_and_inside_the_output() {
        let ordinary = validate_coordinate("x", 71.4, 1920);
        let final_pixel = validate_coordinate("x", 1919.9, 1920);
        let negative_fraction = validate_coordinate("x", -0.1, 1920);
        let extent = validate_coordinate("x", 1920.0, 1920);
        let nan = validate_coordinate("x", f64::NAN, 1920);
        let infinity = validate_coordinate("x", f64::INFINITY, 1920);
        let log = test_log(
            "coordinates_must_be_finite_and_inside_the_output",
            &format!(
                "ordinary={ordinary:?}\nfinal_pixel={final_pixel:?}\nnegative_fraction={negative_fraction:?}\nextent={extent:?}\nnan={nan:?}\ninfinity={infinity:?}\n"
            ),
        );
        assert_eq!(ordinary.unwrap(), 71, "{}", log_context(&log));
        assert_eq!(final_pixel.unwrap(), 1919, "{}", log_context(&log));
        assert!(negative_fraction.is_err(), "{}", log_context(&log));
        assert!(extent.is_err(), "{}", log_context(&log));
        assert!(nan.is_err(), "{}", log_context(&log));
        assert!(infinity.is_err(), "{}", log_context(&log));
    }
}
