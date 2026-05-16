// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tier-1 launcher control logic and Slint shell.
//!
//! M12a intentionally stops at the empty launcher window, hotkey plumbing, and
//! dismissal behavior. Later M12 milestones add the form, tray, and Tier-2 RPC
//! integration.

use std::{
    env,
    ffi::OsString,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use anyhow::{Context, anyhow};
use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use slint::{CloseRequestResponse, ComponentHandle};

slint::slint! {
    export component LauncherWindow inherits Window {
        callback request-hide();
        callback drive-focus-loss-for-test();

        title: "Agent Harbor";
        width: 800px;
        height: 600px;
        background: #111318;
        always-on-top: true;
        forward-focus: key-handler;

        key-handler := FocusScope {
            width: parent.width;
            height: parent.height;

            key-pressed(event) => {
                if (event.text == Key.Escape) {
                    root.request-hide();
                    accept
                } else {
                    reject
                }
            }

            focus-lost(reason) => {
                root.request-hide();
            }
        }

        drive-focus-loss-for-test => {
            key-handler.focus();
            key-handler.clear-focus();
        }
    }
}

/// Default window width required by M12a.
pub const DEFAULT_WINDOW_WIDTH: u32 = 800;

/// Default window height required by M12a.
pub const DEFAULT_WINDOW_HEIGHT: u32 = 600;

/// Environment variable used to configure the launcher global hotkey.
pub const HOTKEY_ENV_VAR: &str = "AH_TIER1_HOTKEY";

/// Runtime configuration for the Tier-1 launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tier1Config {
    /// Global hotkey in `global-hotkey` string syntax, for example
    /// `Super+Shift+Space` or `Cmd+Shift+Space`.
    pub hotkey: String,
    /// Runtime mode. Production uses [`Tier1Mode::Run`]; diagnostic modes are
    /// explicit verification helpers for the M12a acceptance checks.
    pub mode: Tier1Mode,
}

/// Top-level Tier-1 runtime mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tier1Mode {
    /// Run the hidden launcher daemon until the process is terminated.
    Run,
    /// Register the OS global hotkey, synthesize it through X11 XTEST, and
    /// exit once the real hotkey event has made the window visible.
    VerifyHotkeyX11 { timeout: Duration },
    /// Run the real hidden launcher and measure process CPU usage while idle.
    MeasureIdleCpu { duration: Duration },
}

impl Default for Tier1Config {
    fn default() -> Self {
        Self {
            hotkey: default_hotkey_string().to_owned(),
            mode: Tier1Mode::Run,
        }
    }
}

impl Tier1Config {
    /// Build launcher configuration from command-line arguments and the
    /// `AH_TIER1_HOTKEY` environment variable.
    pub fn from_args_and_env<I, S>(args: I) -> anyhow::Result<Self>
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        let mut config = Self {
            hotkey: env::var(HOTKEY_ENV_VAR)
                .ok()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| default_hotkey_string().to_owned()),
            mode: Tier1Mode::Run,
        };

        let mut args = args.into_iter().map(Into::into);
        let _program = args.next();
        while let Some(arg) = args.next() {
            let arg = arg.into_string().map_err(|_| anyhow!("arguments must be valid UTF-8"))?;
            if let Some(value) = arg.strip_prefix("--hotkey=") {
                config.hotkey = validate_hotkey_value(value)?;
            } else if arg == "--hotkey" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--hotkey requires a value"))?
                    .into_string()
                    .map_err(|_| anyhow!("--hotkey value must be valid UTF-8"))?;
                config.hotkey = validate_hotkey_value(&value)?;
            } else if arg == "--verify-hotkey-x11" {
                config.set_mode(Tier1Mode::VerifyHotkeyX11 {
                    timeout: Duration::from_secs(5),
                })?;
            } else if arg == "--verify-hotkey-x11-timeout-ms" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--verify-hotkey-x11-timeout-ms requires a value"))?
                    .into_string()
                    .map_err(|_| {
                        anyhow!("--verify-hotkey-x11-timeout-ms value must be valid UTF-8")
                    })?;
                let timeout = parse_duration_millis(
                    "--verify-hotkey-x11-timeout-ms",
                    &value,
                    Duration::from_millis(1),
                )?;
                config.set_verify_hotkey_timeout(timeout)?;
            } else if arg == "--measure-idle-cpu-seconds" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--measure-idle-cpu-seconds requires a value"))?
                    .into_string()
                    .map_err(|_| anyhow!("--measure-idle-cpu-seconds value must be valid UTF-8"))?;
                let duration = parse_duration_seconds(
                    "--measure-idle-cpu-seconds",
                    &value,
                    Duration::from_secs(1),
                )?;
                config.set_mode(Tier1Mode::MeasureIdleCpu { duration })?;
            } else {
                return Err(anyhow!("unsupported argument: {arg}"));
            }
        }

        // Validate the environment-provided default too.
        config.hotkey = validate_hotkey_value(&config.hotkey)?;
        Ok(config)
    }

    fn set_mode(&mut self, mode: Tier1Mode) -> anyhow::Result<()> {
        if self.mode != Tier1Mode::Run {
            return Err(anyhow!("only one diagnostic mode may be selected"));
        }
        self.mode = mode;
        Ok(())
    }

    fn set_verify_hotkey_timeout(&mut self, timeout: Duration) -> anyhow::Result<()> {
        match self.mode {
            Tier1Mode::Run | Tier1Mode::VerifyHotkeyX11 { .. } => {
                self.mode = Tier1Mode::VerifyHotkeyX11 { timeout };
                Ok(())
            }
            Tier1Mode::MeasureIdleCpu { .. } => Err(anyhow!(
                "--verify-hotkey-x11-timeout-ms cannot be combined with --measure-idle-cpu-seconds"
            )),
        }
    }

    fn hotkey(&self) -> anyhow::Result<HotKey> {
        self.hotkey
            .parse::<HotKey>()
            .with_context(|| format!("invalid hotkey '{}'", self.hotkey))
    }
}

/// Main-thread controller for the Slint launcher window.
pub struct LauncherController {
    ui: LauncherWindow,
    visible: Arc<AtomicBool>,
}

impl LauncherController {
    /// Create the hidden 800x600 launcher window and install local dismissal
    /// handlers. The window is not shown until [`Self::show`] or
    /// [`Self::toggle`] is called.
    pub fn new() -> anyhow::Result<Self> {
        let ui = LauncherWindow::new().context("failed to create Slint launcher window")?;
        let visible = Arc::new(AtomicBool::new(false));
        let window = ui.window();
        window.set_size(slint::PhysicalSize::new(
            DEFAULT_WINDOW_WIDTH,
            DEFAULT_WINDOW_HEIGHT,
        ));

        let weak_for_hide = ui.as_weak();
        let visible_for_hide = Arc::clone(&visible);
        ui.on_request_hide(move || {
            if let Some(ui) = weak_for_hide.upgrade() {
                hide_launcher(&ui, &visible_for_hide);
            }
        });

        let weak_for_close = ui.as_weak();
        let visible_for_close = Arc::clone(&visible);
        window.on_close_requested(move || {
            if let Some(ui) = weak_for_close.upgrade() {
                hide_launcher(&ui, &visible_for_close);
            }
            CloseRequestResponse::KeepWindowShown
        });

        Ok(Self { ui, visible })
    }

    /// Return true when the underlying Slint window is visible.
    pub fn is_visible(&self) -> bool {
        self.ui.window().is_visible()
    }

    /// Expose the underlying Slint window for smoke tests and future host
    /// integrations that need platform-window metadata.
    pub fn window(&self) -> &slint::Window {
        self.ui.window()
    }

    /// Show the launcher window.
    pub fn show(&self) -> anyhow::Result<()> {
        self.ui.show().context("failed to show launcher window")?;
        self.visible.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Hide the launcher window.
    pub fn hide(&self) -> anyhow::Result<()> {
        self.visible.store(false, Ordering::SeqCst);
        self.ui.hide().context("failed to hide launcher window")?;
        let _ = slint::quit_event_loop();
        Ok(())
    }

    /// Toggle visibility. This is the action bound to the global hotkey.
    pub fn toggle(&self) -> anyhow::Result<()> {
        if self.is_visible() {
            self.hide()
        } else {
            self.show()
        }
    }

    /// Synthetic hotkey entry point used by tests and by the global hotkey
    /// event bridge.
    pub fn handle_hotkey_activated(&self) -> anyhow::Result<()> {
        self.toggle()
    }

    /// Exercise Slint's actual `FocusScope.focus-lost` path under the testing
    /// backend, which does not provide a desktop compositor to take focus away.
    /// If the Slint `focus-lost` callback stops requesting hide, this hook will
    /// stop hiding the window too.
    #[doc(hidden)]
    pub fn drive_focus_loss_for_test(&self) {
        self.ui.invoke_drive_focus_loss_for_test();
    }

    fn weak(&self) -> slint::Weak<LauncherWindow> {
        self.ui.as_weak()
    }

    fn visible_state(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.visible)
    }
}

fn hide_launcher(ui: &LauncherWindow, visible: &AtomicBool) {
    visible.store(false, Ordering::SeqCst);
    let _ = ui.hide();
    let _ = slint::quit_event_loop();
}

/// Run the Tier-1 launcher until the Slint event loop exits.
pub fn run(config: Tier1Config) -> anyhow::Result<()> {
    match config.mode.clone() {
        Tier1Mode::Run => run_until_quit(config),
        Tier1Mode::VerifyHotkeyX11 { timeout } => verify_hotkey_x11(config, timeout),
        Tier1Mode::MeasureIdleCpu { duration } => measure_idle_cpu(config, duration),
    }
}

fn run_until_quit(config: Tier1Config) -> anyhow::Result<()> {
    let controller = LauncherController::new()?;
    let (hidden_hotkey_tx, hidden_hotkey_rx) = mpsc::channel();
    let _hotkey = RegisteredHotKey::new(
        config.hotkey()?,
        controller.weak(),
        controller.visible_state(),
        hidden_hotkey_tx,
    )?;

    loop {
        hidden_hotkey_rx.recv().context("global hotkey listener stopped")?;
        controller.show()?;
        slint::run_event_loop().context("Slint event loop failed")?;

        while hidden_hotkey_rx.try_recv().is_ok() {}
    }
}

fn verify_hotkey_x11(config: Tier1Config, timeout: Duration) -> anyhow::Result<()> {
    let controller = LauncherController::new()?;
    ensure_hidden_default_size(&controller)?;
    let hotkey = config.hotkey()?;
    let (hidden_hotkey_tx, hidden_hotkey_rx) = mpsc::channel();
    let _registered_hotkey = RegisteredHotKey::new(
        hotkey,
        controller.weak(),
        controller.visible_state(),
        hidden_hotkey_tx,
    )?;

    write_diagnostic(format_args!(
        "ah-tier1 verify-hotkey-x11: registered hotkey={} hidden=true size={}x{}",
        hotkey, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT
    ));

    let (trigger_result_tx, trigger_result_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let result = platform::trigger_hotkey(hotkey);
        let _ = trigger_result_tx.send(result);
    });

    hidden_hotkey_rx.recv_timeout(timeout).with_context(|| {
        format!(
            "hotkey did not reach runtime global-hotkey handler within {} ms",
            timeout.as_millis()
        )
    })?;

    trigger_result_rx
        .recv_timeout(Duration::from_secs(1))
        .context("hotkey trigger did not report completion")?
        .context("failed to synthesize global hotkey")?;

    controller.show()?;

    if !controller.is_visible() {
        return Err(anyhow!(
            "hotkey did not show launcher window within {} ms",
            timeout.as_millis()
        ));
    }

    write_diagnostic(format_args!("ah-tier1 verify-hotkey-x11: visible=true"));
    Ok(())
}

fn measure_idle_cpu(config: Tier1Config, duration: Duration) -> anyhow::Result<()> {
    let controller = LauncherController::new()?;
    ensure_hidden_default_size(&controller)?;
    let hotkey = config.hotkey()?;
    let (hidden_hotkey_tx, _hidden_hotkey_rx) = mpsc::channel();
    let _registered_hotkey = RegisteredHotKey::new(
        hotkey,
        controller.weak(),
        controller.visible_state(),
        hidden_hotkey_tx,
    )?;
    let start = platform::CpuSample::read().context("failed to read initial CPU sample")?;

    write_diagnostic(format_args!(
        "ah-tier1 measure-idle-cpu: registered hotkey={} hidden=true duration_s={:.3}",
        hotkey,
        duration.as_secs_f64()
    ));

    std::thread::sleep(duration);
    let measurement = platform::CpuSample::read()
        .map(|end| start.measure(end, duration))
        .context("failed to read final CPU sample")?;

    write_diagnostic(format_args!(
        "ah-tier1 measure-idle-cpu: elapsed_s={:.3} process_cpu_s={:.6} cpu_percent={:.4}",
        measurement.elapsed.as_secs_f64(),
        measurement.process_cpu_seconds,
        measurement.cpu_percent
    ));

    if measurement.cpu_percent >= 0.1 {
        return Err(anyhow!(
            "idle CPU {:.4}% exceeds M12a L1d threshold < 0.1%",
            measurement.cpu_percent
        ));
    }

    Ok(())
}

fn ensure_hidden_default_size(controller: &LauncherController) -> anyhow::Result<()> {
    if controller.is_visible() {
        return Err(anyhow!("launcher window must start hidden"));
    }

    let size = controller.window().size();
    if size.width != DEFAULT_WINDOW_WIDTH || size.height != DEFAULT_WINDOW_HEIGHT {
        return Err(anyhow!(
            "launcher window size is {}x{}, expected {}x{}",
            size.width,
            size.height,
            DEFAULT_WINDOW_WIDTH,
            DEFAULT_WINDOW_HEIGHT
        ));
    }

    Ok(())
}

fn write_diagnostic(args: std::fmt::Arguments<'_>) {
    use std::io::Write;

    let mut stderr = std::io::stderr();
    let _ = stderr.write_fmt(args);
    let _ = stderr.write_all(b"\n");
}

struct RegisteredHotKey {
    manager: GlobalHotKeyManager,
    hotkey: HotKey,
}

impl RegisteredHotKey {
    fn new(
        hotkey: HotKey,
        launcher: slint::Weak<LauncherWindow>,
        visible: Arc<AtomicBool>,
        hidden_hotkey_tx: mpsc::Sender<()>,
    ) -> anyhow::Result<Self> {
        let manager =
            GlobalHotKeyManager::new().context("failed to create global hotkey manager")?;
        manager
            .register(hotkey)
            .with_context(|| format!("failed to register global hotkey {hotkey}"))?;

        let hotkey_id = hotkey.id();
        let launcher = Arc::new(launcher);
        GlobalHotKeyEvent::set_event_handler(Some({
            let launcher = Arc::clone(&launcher);
            let visible = Arc::clone(&visible);
            move |event: GlobalHotKeyEvent| {
                if event.id() != hotkey_id || event.state() != HotKeyState::Pressed {
                    return;
                }

                if visible.load(Ordering::SeqCst) {
                    let launcher = Arc::clone(&launcher);
                    let visible = Arc::clone(&visible);
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = launcher.upgrade() {
                            hide_launcher(&ui, &visible);
                        }
                    });
                } else {
                    let _ = hidden_hotkey_tx.send(());
                }
            }
        }));

        Ok(Self { manager, hotkey })
    }
}

impl Drop for RegisteredHotKey {
    fn drop(&mut self) {
        GlobalHotKeyEvent::set_event_handler::<fn(GlobalHotKeyEvent)>(None);
        let _ = self.manager.unregister(self.hotkey);
    }
}

fn default_hotkey_string() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Cmd+Shift+Space"
    }

    #[cfg(not(target_os = "macos"))]
    {
        "Super+Shift+Space"
    }
}

fn validate_hotkey_value(value: &str) -> anyhow::Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("hotkey must not be empty"));
    }
    trimmed
        .parse::<HotKey>()
        .with_context(|| format!("invalid hotkey '{trimmed}'"))?;
    Ok(trimmed.to_owned())
}

fn parse_duration_millis(flag: &str, value: &str, minimum: Duration) -> anyhow::Result<Duration> {
    let millis = value
        .parse::<u64>()
        .with_context(|| format!("{flag} must be an integer number of milliseconds"))?;
    let duration = Duration::from_millis(millis);
    if duration < minimum {
        return Err(anyhow!(
            "{flag} must be at least {} ms",
            minimum.as_millis()
        ));
    }
    Ok(duration)
}

fn parse_duration_seconds(flag: &str, value: &str, minimum: Duration) -> anyhow::Result<Duration> {
    let seconds = value
        .parse::<u64>()
        .with_context(|| format!("{flag} must be an integer number of seconds"))?;
    let duration = Duration::from_secs(seconds);
    if duration < minimum {
        return Err(anyhow!("{flag} must be at least {} s", minimum.as_secs()));
    }
    Ok(duration)
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use x11rb::{
        connection::Connection,
        protocol::{
            xproto::{
                ConnectionExt as XprotoConnectionExt, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, Keycode,
            },
            xtest::ConnectionExt as XtestConnectionExt,
        },
        rust_connection::RustConnection,
    };

    const XK_SPACE: u32 = 0x0020;
    const XK_SHIFT_L: u32 = 0xffe1;
    const XK_CONTROL_L: u32 = 0xffe3;
    const XK_ALT_L: u32 = 0xffe9;
    const XK_SUPER_L: u32 = 0xffeb;

    pub fn trigger_hotkey(hotkey: HotKey) -> anyhow::Result<()> {
        let (conn, screen) = RustConnection::connect(None)
            .context("failed to connect to X11 display for XTEST hotkey synthesis")?;
        conn.xtest_get_version(2, 2)
            .context("failed to query XTEST extension")?
            .reply()
            .context("XTEST extension is unavailable")?;

        let root = conn.setup().roots[screen].root;
        let mut modifiers = Vec::new();
        if hotkey.mods.contains(Modifiers::CONTROL) {
            modifiers.push(XK_CONTROL_L);
        }
        if hotkey.mods.contains(Modifiers::SHIFT) {
            modifiers.push(XK_SHIFT_L);
        }
        if hotkey.mods.contains(Modifiers::ALT) {
            modifiers.push(XK_ALT_L);
        }
        if hotkey.mods.intersects(Modifiers::SUPER | Modifiers::META) {
            modifiers.push(XK_SUPER_L);
        }

        let mut pressed = Vec::new();
        for keysym in modifiers {
            let keycode = keycode_for_keysym(&conn, keysym)?;
            fake_key(&conn, root, KEY_PRESS_EVENT, keycode)?;
            pressed.push(keycode);
        }

        let main_keycode = keycode_for_keysym(&conn, keysym_for_code(hotkey.key)?)?;
        fake_key(&conn, root, KEY_PRESS_EVENT, main_keycode)?;
        fake_key(&conn, root, KEY_RELEASE_EVENT, main_keycode)?;

        for keycode in pressed.into_iter().rev() {
            fake_key(&conn, root, KEY_RELEASE_EVENT, keycode)?;
        }

        conn.flush().context("failed to flush XTEST events")?;
        Ok(())
    }

    fn fake_key(
        conn: &RustConnection,
        root: u32,
        event_type: u8,
        keycode: Keycode,
    ) -> anyhow::Result<()> {
        conn.xtest_fake_input(event_type, keycode, 0, root, 0, 0, 0)
            .context("failed to submit XTEST key event")?
            .check()
            .context("XTEST key event failed")
    }

    fn keysym_for_code(code: Code) -> anyhow::Result<u32> {
        let keysym = match code {
            Code::Space => XK_SPACE,
            Code::KeyA => b'A'.into(),
            Code::KeyB => b'B'.into(),
            Code::KeyC => b'C'.into(),
            Code::KeyD => b'D'.into(),
            Code::KeyE => b'E'.into(),
            Code::KeyF => b'F'.into(),
            Code::KeyG => b'G'.into(),
            Code::KeyH => b'H'.into(),
            Code::KeyI => b'I'.into(),
            Code::KeyJ => b'J'.into(),
            Code::KeyK => b'K'.into(),
            Code::KeyL => b'L'.into(),
            Code::KeyM => b'M'.into(),
            Code::KeyN => b'N'.into(),
            Code::KeyO => b'O'.into(),
            Code::KeyP => b'P'.into(),
            Code::KeyQ => b'Q'.into(),
            Code::KeyR => b'R'.into(),
            Code::KeyS => b'S'.into(),
            Code::KeyT => b'T'.into(),
            Code::KeyU => b'U'.into(),
            Code::KeyV => b'V'.into(),
            Code::KeyW => b'W'.into(),
            Code::KeyX => b'X'.into(),
            Code::KeyY => b'Y'.into(),
            Code::KeyZ => b'Z'.into(),
            _ => {
                return Err(anyhow!(
                    "X11 hotkey verification does not support synthesizing key {:?}",
                    code
                ));
            }
        };
        Ok(keysym)
    }

    fn keycode_for_keysym(conn: &RustConnection, keysym: u32) -> anyhow::Result<Keycode> {
        let setup = conn.setup();
        let min_keycode = setup.min_keycode;
        let keycode_count = setup.max_keycode - min_keycode + 1;
        let mapping = conn
            .get_keyboard_mapping(min_keycode, keycode_count)
            .context("failed to read X11 keyboard mapping")?
            .reply()
            .context("failed to receive X11 keyboard mapping")?;

        let keysyms_per_keycode = mapping.keysyms_per_keycode as usize;
        mapping
            .keysyms
            .chunks(keysyms_per_keycode)
            .position(|keysyms| keysyms.contains(&keysym))
            .map(|index| min_keycode + index as u8)
            .ok_or_else(|| anyhow!("X11 keysym 0x{keysym:x} is not mapped to a keycode"))
    }

    pub struct CpuSample {
        process_ticks: u64,
        ticks_per_second: u64,
    }

    impl CpuSample {
        pub fn read() -> anyhow::Result<Self> {
            let stat = std::fs::read_to_string("/proc/self/stat")
                .context("failed to read /proc/self/stat")?;
            let process_ticks = process_ticks_from_stat(&stat)?;
            let ticks_per_second = ticks_per_second()?;
            Ok(Self {
                process_ticks,
                ticks_per_second,
            })
        }

        pub fn measure(self, end: Self, elapsed: Duration) -> CpuMeasurement {
            let delta_ticks = end.process_ticks.saturating_sub(self.process_ticks);
            let process_cpu_seconds = delta_ticks as f64 / self.ticks_per_second as f64;
            let cpu_percent = process_cpu_seconds / elapsed.as_secs_f64() * 100.0;
            CpuMeasurement {
                elapsed,
                process_cpu_seconds,
                cpu_percent,
            }
        }
    }

    pub struct CpuMeasurement {
        pub elapsed: Duration,
        pub process_cpu_seconds: f64,
        pub cpu_percent: f64,
    }

    fn process_ticks_from_stat(stat: &str) -> anyhow::Result<u64> {
        let after_comm = stat
            .rfind(") ")
            .and_then(|index| stat.get(index + 2..))
            .ok_or_else(|| anyhow!("malformed /proc/self/stat: missing comm terminator"))?;
        let fields = after_comm.split_whitespace().collect::<Vec<_>>();
        let utime = fields
            .get(11)
            .ok_or_else(|| anyhow!("malformed /proc/self/stat: missing utime"))?
            .parse::<u64>()
            .context("failed to parse /proc/self/stat utime")?;
        let stime = fields
            .get(12)
            .ok_or_else(|| anyhow!("malformed /proc/self/stat: missing stime"))?
            .parse::<u64>()
            .context("failed to parse /proc/self/stat stime")?;
        Ok(utime + stime)
    }

    fn ticks_per_second() -> anyhow::Result<u64> {
        // POSIX exposes process CPU accounting in clock ticks; Linux reports
        // the tick frequency through sysconf(_SC_CLK_TCK).
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if ticks <= 0 {
            return Err(anyhow!("sysconf(_SC_CLK_TCK) returned {ticks}"));
        }
        Ok(ticks as u64)
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use super::*;

    pub fn trigger_hotkey(_hotkey: HotKey) -> anyhow::Result<()> {
        Err(anyhow!(
            "--verify-hotkey-x11 is only available on Linux/X11"
        ))
    }

    pub struct CpuSample;

    impl CpuSample {
        pub fn read() -> anyhow::Result<Self> {
            Err(anyhow!(
                "--measure-idle-cpu-seconds is currently implemented with Linux /proc"
            ))
        }

        pub fn measure(self, _end: Self, _elapsed: Duration) -> CpuMeasurement {
            unreachable!("non-Linux CPU samples cannot be constructed")
        }
    }

    pub struct CpuMeasurement {
        pub elapsed: Duration,
        pub process_cpu_seconds: f64,
        pub cpu_percent: f64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_hotkey_override() {
        let config = Tier1Config::from_args_and_env(["ah-tier1", "--hotkey", "Ctrl+Shift+Space"])
            .expect("valid hotkey");

        assert_eq!(config.hotkey, "Ctrl+Shift+Space");
    }
}
