// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The fixture agent's standard output is the agent's transcript under test
// (what a native TUI prints), not logging.
#![allow(clippy::disallowed_methods)]

//! A mock native agent that makes one scripted model turn through Agent
//! Harbor's transparent request capture (`specs/SSH-Remote-Sessions.md`
//! SRS-AREQ2).
//!
//! It stands in for the Codex CLI in
//! `remote_agent_matrix_native_tui_command_lands_on_real_remote_fs`
//! (`crates/ah-cli/tests/remote_agent_matrix.rs`), registered as the Codex
//! binary through `AH_CODEX_BINARY`, so `ah agent start --agent codex` launches
//! it exactly as it launches Codex: inside the capture wrapper
//! (`llm-api-proxy raw-tls-mitm-launch`), with the command-trace shim loaded and
//! the wrapper's connect redirect and per-session CA in its environment.
//!
//! What it does, in the order a native agent does it:
//!
//! 1. `--version` (anywhere in argv) prints a Codex-style version line and
//!    exits, because `ah agent start` probes the agent's version first.
//! 2. It reads the prompt: the last argument, or standard input when that
//!    argument is `-` (how the Codex launcher passes a prompt to `codex exec`).
//! 3. It sends the prompt to Codex's real provider endpoint,
//!    `https://api.openai.com/v1/responses` (the OpenAI Responses API,
//!    <https://platform.openai.com/docs/api-reference/responses/create>),
//!    declaring one function tool, `shell_command`. It does not override the
//!    endpoint: the TCP connect goes to the provider's address and the
//!    command-trace shim's connect redirect moves it to the capture MITM,
//!    which answers from the scripted backend and registers the tool call's
//!    command in the routing allowlist before the answer reaches the agent
//!    (`specs/Proxy-Driven-Command-Routing.md`).
//! 4. It runs the `shell_command` the model declared with `/bin/sh -c`, as a
//!    child process, so the shim sees the exec, finds it declared and routes
//!    it (to the remote command-exec service in an `ah ssh` session).
//! 5. It sends the command's output back as the tool result and prints the
//!    model's closing text.
//!
//! It is a compiled executable on purpose: on macOS a `#!/bin/sh` script runs
//! under the SIP-protected `/bin/sh`, dyld drops the shim from it, and the
//! script's own exec is never seen.
//!
//! It fails closed instead of reaching a real provider:
//!
//! * it refuses to start without a connect redirect
//!   (`AH_CMDTRACE_CONNECT_REDIRECTS`) and dials only the provider addresses
//!   that redirect names (no DNS lookup of its own), so its only TCP connects
//!   are ones the shim moves to the loopback MITM;
//! * it refuses to dial unless the command-trace shim, which performs that
//!   redirect, is actually mapped into its own process (an environment that
//!   names a redirect proves nothing when the loader dropped the shim), so a
//!   launch without the shim fails before any packet leaves the host;
//! * it trusts only the capture CA (`CODEX_CA_CERTIFICATE`, else the MITM's
//!   `ca.pem` named by `NODE_EXTRA_CA_CERTS`), never the built-in or system
//!   roots, so a connect the shim did not redirect fails the TLS handshake
//!   before any request byte is sent;
//! * it ignores every proxy variable (`HTTPS_PROXY` and friends).
//!
//! The provider credential it sends is whatever the launch gave it
//! (`OPENAI_API_KEY` / `CODEX_API_KEY`): in the test that is the scenario's
//! throwaway key, which a real provider would reject.

use std::io::{Read as _, Write as _};
use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::{Value, json};

/// The provider host a Codex CLI configured with an API key dials.
const PROVIDER_HOST: &str = "api.openai.com";
/// The Responses API endpoint on [`PROVIDER_HOST`].
const RESPONSES_URL: &str = "https://api.openai.com/v1/responses";
/// The single tool the mock declares. Codex 0.131+ declares its shell tool
/// under this name with a `command` string argument; the scenario backend maps
/// a scenario `runCmd` onto the declared shell tool.
const SHELL_TOOL: &str = "shell_command";
/// The command-trace shim's connect-redirect rules
/// (`crates/ah-command-trace-shim/src/net_redirect.rs`).
const ENV_CONNECT_REDIRECTS: &str = "AH_CMDTRACE_CONNECT_REDIRECTS";
/// Ceiling on one model request. The scripted backend answers in
/// milliseconds; this only bounds a broken capture path.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--version") {
        println!("codex-cli 0.0.0-mock-native-agent");
        return;
    }
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = writeln!(
                std::io::stderr(),
                "mock-native-agent: tokio runtime: {error}"
            );
            std::process::exit(2);
        }
    };
    if let Err(error) = runtime.block_on(run(&args)) {
        let _ = writeln!(std::io::stderr(), "mock-native-agent: {error:#}");
        std::process::exit(2);
    }
}

async fn run(args: &[String]) -> Result<()> {
    let prompt = read_prompt(args)?;
    let client = provider_client()?;
    let api_key = std::env::var("OPENAI_API_KEY")
        .or_else(|_| std::env::var("CODEX_API_KEY"))
        .ok()
        .filter(|key| !key.trim().is_empty());

    let user_message = json!({
        "type": "message",
        "role": "user",
        "content": [{"type": "input_text", "text": prompt}],
    });
    let first = send(
        &client,
        api_key.as_deref(),
        &request_body(vec![user_message.clone()]),
    )
    .await
    .context("first model request")?;
    print_assistant_text(&first);

    let call = shell_call(&first).ok_or_else(|| {
        anyhow!("the model declared no `{SHELL_TOOL}` call; the response was {first}")
    })?;
    println!("$ {}", call.command);
    let output = run_declared_command(&call.command)?;
    print!("{output}");

    let follow_up = vec![
        user_message,
        json!({
            "type": "function_call",
            "call_id": call.call_id,
            "name": SHELL_TOOL,
            "arguments": call.arguments,
        }),
        json!({
            "type": "function_call_output",
            "call_id": call.call_id,
            "output": output,
        }),
    ];
    let second = send(&client, api_key.as_deref(), &request_body(follow_up))
        .await
        .context("tool-result model request")?;
    print_assistant_text(&second);
    Ok(())
}

/// The prompt: the last argument, or standard input when it is `-`.
fn read_prompt(args: &[String]) -> Result<String> {
    let last = args.last().ok_or_else(|| anyhow!("no prompt argument"))?;
    if last != "-" {
        return Ok(last.clone());
    }
    let mut prompt = String::new();
    std::io::stdin()
        .read_to_string(&mut prompt)
        .context("read the prompt from stdin")?;
    Ok(prompt.trim().to_string())
}

/// A provider client that can reach only the capture MITM (module docs).
fn provider_client() -> Result<reqwest::Client> {
    let addresses = redirected_provider_addresses()?;
    let ca_path = std::env::var_os("CODEX_CA_CERTIFICATE")
        .or_else(|| std::env::var_os("NODE_EXTRA_CA_CERTS"))
        .ok_or_else(|| {
            anyhow!(
                "no capture CA (CODEX_CA_CERTIFICATE / NODE_EXTRA_CA_CERTS): refusing to dial \
                 the provider without the capture's trust"
            )
        })?;
    let ca_pem = std::fs::read(&ca_path)
        .with_context(|| format!("read capture CA {}", ca_path.to_string_lossy()))?;
    let ca = reqwest::Certificate::from_pem(&ca_pem).context("parse capture CA")?;
    reqwest::Client::builder()
        .use_rustls_tls()
        .tls_built_in_root_certs(false)
        .add_root_certificate(ca)
        .no_proxy()
        .resolve_to_addrs(PROVIDER_HOST, &addresses)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .context("build the provider client")
}

/// The `:443` destinations the shim's connect redirect moves to the capture
/// MITM. The redirect is keyed by resolved address (the wrapper resolved the
/// provider hosts when it started), so dialing exactly these addresses keeps
/// every connect inside the redirect even when the provider's DNS answer has
/// changed since.
fn redirected_provider_addresses() -> Result<Vec<SocketAddr>> {
    if !command_trace_shim_is_loaded() {
        bail!(
            "the command-trace shim is not loaded into this process: refusing to dial \
             {PROVIDER_HOST}, because nothing would redirect the connect to the capture"
        );
    }
    let rules = std::env::var(ENV_CONNECT_REDIRECTS).unwrap_or_default();
    let addresses = parse_redirect_sources(&rules);
    if addresses.is_empty() {
        bail!(
            "no connect redirect in {ENV_CONNECT_REDIRECTS} ({rules:?}): refusing to dial \
             {PROVIDER_HOST} outside the capture"
        );
    }
    Ok(addresses)
}

/// File-name stem of the command-trace shim library in either of its builds
/// (`libah_command_trace_shim.{so,dylib}` and the `_static` variant). Looked
/// for on Linux and macOS only.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const SHIM_LIBRARY_STEM: &str = "libah_command_trace_shim";

/// Whether the command-trace shim is mapped into this process: on Linux a
/// mapping in `/proc/self/maps` (proc(5)), on macOS an image dyld loaded
/// (`_dyld_get_image_name`, dyld(3)). Any other platform answers `false`, so
/// the mock never dials there.
fn command_trace_shim_is_loaded() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/self/maps")
            .is_ok_and(|maps| maps.lines().any(|line| line.contains(SHIM_LIBRARY_STEM)))
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: dyld's image table may grow concurrently; an index past the
        // end yields a null name, which is skipped. A non-null name is a
        // NUL-terminated string dyld owns for the image's lifetime.
        let count = unsafe { _dyld_image_count() };
        (0..count).any(|index| {
            let name = unsafe { _dyld_get_image_name(index) };
            !name.is_null()
                && unsafe { std::ffi::CStr::from_ptr(name) }
                    .to_string_lossy()
                    .contains(SHIM_LIBRARY_STEM)
        })
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        false
    }
}

// dyld's image-list API (dyld(3), `<mach-o/dyld.h>`), exported by libSystem.
// Declared here because the `libc` crate deprecates its bindings in favour of
// `mach2`, a dependency this one lookup does not justify.
#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn _dyld_image_count() -> u32;
    fn _dyld_get_image_name(image_index: u32) -> *const std::ffi::c_char;
}

/// The `:443` sources of `DEST:PORT=REDIRECT:PORT,…` rules, in rule order.
/// IPv4 sources only when there are any: the redirect target is a loopback
/// IPv4 listener, and an IPv4 socket is the one the shim can always re-point
/// at it.
fn parse_redirect_sources(rules: &str) -> Vec<SocketAddr> {
    let sources: Vec<SocketAddr> = rules
        .split(',')
        .filter_map(|rule| rule.split_once('='))
        .filter_map(|(from, _)| from.trim().parse::<SocketAddr>().ok())
        .filter(|from| from.port() == 443 && !from.ip().is_loopback())
        .collect();
    if sources.iter().any(SocketAddr::is_ipv4) {
        sources.into_iter().filter(SocketAddr::is_ipv4).collect()
    } else {
        sources
    }
}

fn request_body(input: Vec<Value>) -> Value {
    json!({
        "model": "mock-native-agent",
        "stream": false,
        "input": input,
        "tools": [{
            "type": "function",
            "name": SHELL_TOOL,
            "description": "Run a shell command in the workspace.",
            "parameters": {
                "type": "object",
                "properties": {"command": {"type": "string"}},
                "required": ["command"],
            },
        }],
    })
}

async fn send(client: &reqwest::Client, api_key: Option<&str>, body: &Value) -> Result<Value> {
    let mut request = client.post(RESPONSES_URL).json(body);
    if let Some(key) = api_key {
        request = request.bearer_auth(key);
    }
    let response = request.send().await.context("POST /v1/responses")?;
    let status = response.status();
    let text = response.text().await.context("read the model response")?;
    if !status.is_success() {
        bail!("the model endpoint answered {status}: {text}");
    }
    serde_json::from_str(&text).with_context(|| format!("parse the model response: {text}"))
}

/// One declared `shell_command` call of a Responses `output`.
struct ShellCall {
    call_id: String,
    arguments: String,
    command: String,
}

fn shell_call(response: &Value) -> Option<ShellCall> {
    response.get("output")?.as_array()?.iter().find_map(|item| {
        if item.get("type")?.as_str()? != "function_call"
            || item.get("name")?.as_str()? != SHELL_TOOL
        {
            return None;
        }
        let arguments = item.get("arguments")?.as_str()?.to_string();
        let parsed: Value = serde_json::from_str(&arguments).ok()?;
        let command = parsed.get("command").or_else(|| parsed.get("cmd"))?.as_str()?.to_string();
        let call_id = item.get("call_id").or_else(|| item.get("id"))?.as_str()?.to_string();
        Some(ShellCall {
            call_id,
            arguments,
            command,
        })
    })
}

fn print_assistant_text(response: &Value) {
    let Some(output) = response.get("output").and_then(Value::as_array) else {
        return;
    };
    for item in output.iter().filter(|item| item["type"] == "message") {
        for part in item["content"].as_array().into_iter().flatten() {
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                println!("{text}");
            }
        }
    }
}

/// Run the declared command as a child process, the way a native agent's
/// shell tool does, and return what it printed (stdout, then stderr).
fn run_declared_command(command: &str) -> Result<String> {
    let output = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(command)
        .output()
        .with_context(|| format!("run the declared command {command:?}"))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    if !output.status.success() {
        bail!("the declared command failed ({}): {text}", output.status);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_sources_keep_only_non_loopback_tls_destinations() {
        let sources = parse_redirect_sources(
            "104.18.33.45:443=127.0.0.1:5000, [2606:4700::6812:212d]:443=127.0.0.1:5000,\
             127.0.0.1:443=127.0.0.1:5000,104.18.33.45:80=127.0.0.1:5001,garbage",
        );
        assert_eq!(
            sources,
            vec!["104.18.33.45:443".parse::<SocketAddr>().unwrap()]
        );
    }

    #[test]
    fn redirect_sources_fall_back_to_ipv6_when_there_is_no_ipv4() {
        let sources = parse_redirect_sources("[2606:4700::6812:212d]:443=127.0.0.1:5000");
        assert_eq!(
            sources,
            vec!["[2606:4700::6812:212d]:443".parse::<SocketAddr>().unwrap()]
        );
    }

    #[test]
    fn shell_call_reads_the_declared_command() {
        let response = json!({"output": [
            {"type": "message", "content": [{"type": "output_text", "text": "hi"}]},
            {"type": "function_call", "name": "shell_command", "call_id": "c1",
             "arguments": "{\"command\":\"echo hi\"}"},
        ]});
        let call = shell_call(&response).expect("a shell call");
        assert_eq!(call.call_id, "c1");
        assert_eq!(call.command, "echo hi");
    }

    #[test]
    fn the_shim_is_not_loaded_into_the_test_process() {
        // The unit tests run without the command-trace shim, so the mock's
        // guard must see it absent and refuse to dial.
        assert!(!command_trace_shim_is_loaded());
        assert!(redirected_provider_addresses().is_err());
    }

    #[test]
    fn shell_call_ignores_other_tools() {
        let response = json!({"output": [
            {"type": "function_call", "name": "apply_patch", "call_id": "c1",
             "arguments": "{\"command\":\"echo hi\"}"},
        ]});
        assert!(shell_call(&response).is_none());
    }
}
