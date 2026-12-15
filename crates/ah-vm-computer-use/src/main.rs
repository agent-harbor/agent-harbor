// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//! `ah-vm-computer-use` — a thin CLI over the VM-powered Computer Use library
//! (VM4). It drives a guest VM purely through the hypervisor's VNC surface:
//! screenshot / OCR / click / type / key, plus the composite `click-text` and
//! `wait-text` verbs.
//!
//! The target is selected once, up front:
//!
//! - `--vnc-url vnc://[:password@]host:port` — connect directly to any RFB server
//!   (works on every host).
//! - `--vm <tart-name>` — (macOS only) `tart run <name> --vnc-experimental`,
//!   scrape the printed `vnc://` endpoint, connect, and stop the VM on exit.
//! - `--allow-unauthenticated` — accept a server offering only RFB security
//!   type None (refused by default).
//!
//! This binary is deliberately **thin**: each subcommand is a few lines over the
//! library ([`ah_vm_computer_use::Desktop`] and friends), so the library — not the
//! CLI — is where the tested logic lives.
//
// A CLI's whole job is to write results to stdout/stderr, so the workspace-wide
// ban on `println!`/`eprintln!` (a production-library rule) is lifted here at the
// single process entry point — the same exception `tests/live_capture.rs` takes.
#![allow(clippy::disallowed_methods)]

use ah_vm_computer_use::{Desktop, MatchStrategy, Screen, VncClient, VncUrl, default_backend};
use std::process::ExitCode;
use std::time::Duration;

/// How the VM was reached, so we can clean it up on exit.
enum Target {
    /// A direct `vnc://` URL (nothing to tear down).
    Url,
    /// A Tart VM we started; stop it on drop (macOS only).
    #[cfg(target_os = "macos")]
    Tart(ah_vm_computer_use::tart::TartVnc),
}

impl Drop for Target {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        if let Target::Tart(t) = self {
            let _ = t.child.kill();
            let _ = t.child.wait();
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1).collect::<Vec<_>>();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        print_usage();
        return Ok(());
    }

    // Parse the target selector (must precede the subcommand).
    let mut vnc_url: Option<String> = None;
    let mut vm_name: Option<String> = None;
    let mut allow_unauthenticated = false;
    while !args.is_empty() {
        match args[0].as_str() {
            "--vnc-url" => {
                vnc_url = Some(take_value(&mut args, "--vnc-url")?);
            }
            "--vm" => {
                vm_name = Some(take_value(&mut args, "--vm")?);
            }
            "--allow-unauthenticated" => {
                args.remove(0);
                allow_unauthenticated = true;
            }
            _ => break,
        }
    }

    if args.is_empty() {
        return Err("expected a subcommand after the target selector".into());
    }
    let command = args.remove(0);

    // Establish the target + a connected client (kept alive by `_target`).
    let (mut client, _target) = connect(
        vnc_url.as_deref(),
        vm_name.as_deref(),
        allow_unauthenticated,
    )?;

    match command.as_str() {
        "screenshot" => cmd_screenshot(&mut client, &args),
        "ocr" => cmd_ocr(&mut client),
        "click" => cmd_click(&mut client, &args),
        "move" => cmd_move(&mut client, &args),
        "click-text" => cmd_click_text(&mut client, &args),
        "type" => cmd_type(&mut client, &args),
        "key" => cmd_key(&mut client, &args),
        "wait-text" => cmd_wait_text(&mut client, &args),
        other => Err(format!("unknown subcommand {other:?}; run with --help")),
    }
}

/// Connect to the selected target, returning the client and a guard that stops a
/// Tart VM (if we started one) when dropped.
fn connect(
    vnc_url: Option<&str>,
    vm_name: Option<&str>,
    allow_unauthenticated: bool,
) -> Result<(VncClient<std::net::TcpStream>, Target), String> {
    match (vnc_url, vm_name) {
        (Some(_), Some(_)) => Err("pass only one of --vnc-url / --vm".into()),
        (Some(raw), None) => {
            let url = VncUrl::parse(raw).map_err(|e| e.to_string())?;
            let client =
                VncClient::connect_with(&url, allow_unauthenticated).map_err(|e| e.to_string())?;
            Ok((client, Target::Url))
        }
        (None, Some(name)) => connect_tart(name, allow_unauthenticated),
        (None, None) => Err("select a target: --vnc-url <url> or --vm <tart-name>".into()),
    }
}

#[cfg(target_os = "macos")]
fn connect_tart(
    name: &str,
    allow_unauthenticated: bool,
) -> Result<(VncClient<std::net::TcpStream>, Target), String> {
    use ah_vm_computer_use::tart;
    let tart_vnc = tart::run_vnc(name).map_err(|e| e.to_string())?;
    // Retry the TCP connect briefly: the endpoint prints before the RFB server is
    // necessarily accepting.
    let mut last_err = String::new();
    for _ in 0..50 {
        match VncClient::connect_with(&tart_vnc.url, allow_unauthenticated) {
            Ok(client) => return Ok((client, Target::Tart(tart_vnc))),
            Err(e) => {
                last_err = e.to_string();
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
    Err(format!("failed to connect to tart VM {name:?}: {last_err}"))
}

#[cfg(not(target_os = "macos"))]
fn connect_tart(
    _name: &str,
    _allow_unauthenticated: bool,
) -> Result<(VncClient<std::net::TcpStream>, Target), String> {
    Err("--vm is macOS-only (needs Tart); use --vnc-url on this host".into())
}

fn cmd_screenshot(
    client: &mut VncClient<std::net::TcpStream>,
    args: &[String],
) -> Result<(), String> {
    let out = flag_value(args, "--out");
    let fb = client.capture_framebuffer().map_err(|e| e.to_string())?;
    match out {
        Some(path) => {
            write_ppm(&path, &fb).map_err(|e| format!("write {path}: {e}"))?;
            println!("wrote {}x{} screenshot to {path}", fb.width, fb.height);
        }
        None => println!(
            "captured {}x{} framebuffer ({} RGBA bytes); pass --out <file.ppm> to save",
            fb.width,
            fb.height,
            fb.rgba.len()
        ),
    }
    Ok(())
}

fn cmd_ocr(client: &mut VncClient<std::net::TcpStream>) -> Result<(), String> {
    let ocr = default_backend().map_err(|e| e.to_string())?;
    let mut desktop = Desktop::new(client, ocr);
    let observations = desktop.ocr().map_err(|e| e.to_string())?;
    println!("{} text run(s):", observations.len());
    for o in observations {
        let b = o.bbox_px;
        println!(
            "  [{:>4},{:>4} {:>4}x{:>4}] ({:.2}) {:?}",
            b.x, b.y, b.width, b.height, o.confidence, o.text
        );
    }
    Ok(())
}

fn cmd_click(client: &mut VncClient<std::net::TcpStream>, args: &[String]) -> Result<(), String> {
    let (x, y) = xy(args)?;
    client.click(x, y).map_err(|e| e.to_string())?;
    println!("clicked ({x}, {y})");
    Ok(())
}

fn cmd_move(client: &mut VncClient<std::net::TcpStream>, args: &[String]) -> Result<(), String> {
    let (x, y) = xy(args)?;
    Screen::move_to(client, x, y).map_err(|e| e.to_string())?;
    println!("moved to ({x}, {y})");
    Ok(())
}

fn cmd_click_text(
    client: &mut VncClient<std::net::TcpStream>,
    args: &[String],
) -> Result<(), String> {
    let query = positional(args).ok_or("click-text needs a <query>")?;
    let strategy = parse_strategy(args)?;
    let ocr = default_backend().map_err(|e| e.to_string())?;
    let mut desktop = Desktop::new(client, ocr);
    let bbox = desktop.click_text_with(&query, strategy).map_err(|e| e.to_string())?;
    let (cx, cy) = bbox.center();
    println!("clicked text {query:?} at box center ({cx}, {cy})");
    Ok(())
}

fn cmd_type(client: &mut VncClient<std::net::TcpStream>, args: &[String]) -> Result<(), String> {
    let text = positional(args).ok_or("type needs <text>")?;
    Screen::type_text(client, &text).map_err(|e| e.to_string())?;
    println!("typed {text:?}");
    Ok(())
}

fn cmd_key(client: &mut VncClient<std::net::TcpStream>, args: &[String]) -> Result<(), String> {
    let combo = positional(args).ok_or("key needs a <combo> (e.g. return, ctrl+c)")?;
    Screen::key(client, &combo).map_err(|e| e.to_string())?;
    println!("sent key {combo:?}");
    Ok(())
}

fn cmd_wait_text(
    client: &mut VncClient<std::net::TcpStream>,
    args: &[String],
) -> Result<(), String> {
    use ah_vm_computer_use::WaitConfig;
    let query = positional(args).ok_or("wait-text needs a <query>")?;
    let timeout = flag_value(args, "--timeout")
        .map(|s| s.parse::<u64>().map_err(|_| "--timeout must be seconds".to_string()))
        .transpose()?
        .unwrap_or(10);
    let poll = flag_value(args, "--poll")
        .map(|s| s.parse::<u64>().map_err(|_| "--poll must be milliseconds".to_string()))
        .transpose()?
        .unwrap_or(500);
    let ocr = default_backend().map_err(|e| e.to_string())?;
    let mut desktop = Desktop::new(client, ocr);
    let cfg = WaitConfig::new(Duration::from_secs(timeout), Duration::from_millis(poll));
    let bbox = desktop
        .wait_text(&query, cfg, MatchStrategy::Unique)
        .map_err(|e| e.to_string())?;
    let (cx, cy) = bbox.center();
    println!("text {query:?} appeared; box center ({cx}, {cy})");
    Ok(())
}

// ---- tiny arg helpers (no clap: keeps the crate dependency-free) ----

/// Pop `flag` and its following value off the front of `args`.
fn take_value(args: &mut Vec<String>, flag: &str) -> Result<String, String> {
    args.remove(0); // the flag itself
    if args.is_empty() {
        return Err(format!("{flag} needs a value"));
    }
    Ok(args.remove(0))
}

/// The value following `flag` anywhere in `args`, if present.
fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned()
}

/// The first argument that is not a flag or a flag's value.
fn positional(args: &[String]) -> Option<String> {
    let mut skip_next = false;
    for (i, a) in args.iter().enumerate() {
        if skip_next {
            skip_next = false;
            continue;
        }
        if a.starts_with("--") {
            skip_next = true; // assume it takes a value
            continue;
        }
        return Some(args[i].clone());
    }
    None
}

/// Parse `<x> <y>` from the first two positional integer arguments.
fn xy(args: &[String]) -> Result<(u16, u16), String> {
    let nums: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    if nums.len() < 2 {
        return Err("expected <x> <y> framebuffer pixel coordinates".into());
    }
    let x = nums[0].parse::<u16>().map_err(|_| "x must be a pixel coordinate")?;
    let y = nums[1].parse::<u16>().map_err(|_| "y must be a pixel coordinate")?;
    Ok((x, y))
}

/// Parse `--strategy unique|first|nearest:X,Y` (default `unique`).
fn parse_strategy(args: &[String]) -> Result<MatchStrategy, String> {
    match flag_value(args, "--strategy").as_deref() {
        None | Some("unique") => Ok(MatchStrategy::Unique),
        Some("first") => Ok(MatchStrategy::First),
        Some(s) if s.starts_with("nearest:") => {
            let coords = &s["nearest:".len()..];
            let (a, b) = coords.split_once(',').ok_or("nearest strategy needs X,Y")?;
            let x = a.parse::<u16>().map_err(|_| "nearest X must be a pixel")?;
            let y = b.parse::<u16>().map_err(|_| "nearest Y must be a pixel")?;
            Ok(MatchStrategy::NearestTo(x, y))
        }
        Some(other) => Err(format!("unknown --strategy {other:?}")),
    }
}

/// Write an RGBA [`Framebuffer`](ah_vm_computer_use::Framebuffer) as a binary PPM
/// (P6, RGB — alpha dropped). PPM is trivial and needs no image-encoding
/// dependency, and every image viewer reads it.
fn write_ppm(path: &str, fb: &ah_vm_computer_use::Framebuffer) -> std::io::Result<()> {
    use std::io::Write;
    let mut buf = Vec::with_capacity(fb.rgba.len());
    buf.extend_from_slice(format!("P6\n{} {}\n255\n", fb.width, fb.height).as_bytes());
    for px in fb.rgba.chunks_exact(4) {
        buf.extend_from_slice(&px[..3]); // RGB, drop A
    }
    std::fs::File::create(path)?.write_all(&buf)
}

fn print_usage() {
    let hint = "framebuffer pixels (top-left origin)";
    println!(
        "ah-vm-computer-use — drive a guest VM through its VNC framebuffer (VM4)\n\
\n\
USAGE:\n\
    ah-vm-computer-use <--vnc-url <url> | --vm <tart-name>> [--allow-unauthenticated] <command> [args]\n\
\n\
TARGET:\n\
    --vnc-url vnc://[:pass@]host:port   any RFB server (all hosts)\n\
    --vm <tart-name>                    tart run --vnc-experimental (macOS only)\n\
    --allow-unauthenticated             accept a server offering only security type None\n\
\n\
COMMANDS:\n\
    screenshot [--out <file.ppm>]       capture the framebuffer\n\
    ocr                                 recognize on-screen text + boxes\n\
    click <x> <y>                       left-click at {hint}\n\
    move <x> <y>                        move the pointer\n\
    click-text <query> [--strategy S]   locate text and click its center\n\
                                        S = unique (default) | first | nearest:X,Y\n\
    type <text>                         type a string\n\
    key <combo>                         send a key/chord (return, ctrl+c, ...)\n\
    wait-text <query> [--timeout SECS] [--poll MS]\n\
                                        poll until the text appears\n"
    );
}
