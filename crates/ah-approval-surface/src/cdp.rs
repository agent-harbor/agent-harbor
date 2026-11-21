// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A [`PageDriver`] over the Chrome DevTools Protocol
//! (<https://chromedevtools.github.io/devtools-protocol/>), for the Chromium
//! that hosts an approval request's surface.
//!
//! The browser is driven over its **debugging pipe**, never over a debugging
//! port (APR-AREQ6 of `specs/Interactive-Login-Requests.md`): started with
//! `--remote-debugging-pipe`, Chromium reads protocol messages from its file
//! descriptor 3 and writes its replies to file descriptor 4, each message a
//! JSON text followed by a NUL byte
//! (<https://peter.sh/experiments/chromium-command-line-switches/#remote-debugging-pipe>).
//! It opens no TCP listener and writes no `DevToolsActivePort` file, so no
//! other local process can attach to it: the only other end of the pipe is
//! held by the process that started the browser ([`crate::browser`]), which
//! hands it to the server's [`CdpConnection`].
//!
//! One [`CdpConnection`] multiplexes the pipe: every command gets a number, a
//! reader task hands each reply to the command with the same number, and
//! events are ignored. A [`CdpPageDriver`] is attached to the first page target
//! as a flattened session (`Target.attachToTarget` with `flatten: true`,
//! <https://chromedevtools.github.io/devtools-protocol/tot/Target/#method-attachToTarget>),
//! and is cheap to clone: clones share the connection and the session.
//! Everything that reads or changes the page is one `Runtime.evaluate` of a
//! script this module owns, which receives its arguments JSON-encoded; none of
//! them takes script text from a caller.
//!
//! Nothing here logs a command's parameters: a value being set travels in one,
//! and the log of a surface must stay free of it. Only the method name is
//! traced, and the bytes of every command are wiped from memory once written.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::driver::{ClickTarget, DriverError, PageDriver};
use crate::field::FieldDescriptor;

/// How long one command, or one wait for a page to load, may take.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);

/// The script prelude every page script shares: element lookup that insists on
/// exactly one match, and the descriptor of a form control.
const PRELUDE: &str = r#"
const ahOne = (selector) => {
  let found;
  try { found = document.querySelectorAll(selector); }
  catch (e) { return { error: 'invalid' }; }
  if (found.length === 0) return { error: 'none' };
  if (found.length > 1) return { error: 'many', count: found.length };
  return { element: found[0] };
};
const ahKind = (e) => {
  const tag = e.tagName.toLowerCase();
  if (tag === 'input' || tag === 'textarea' || tag === 'select') return tag;
  return e.isContentEditable ? 'contenteditable' : null;
};
const ahOtherOriginAction = (e) => {
  // A submit control can override the form's action; the first target that
  // leaves the page's origin is the one that matters.
  if (!e.form) return '';
  let action = '';
  try { action = new URL(e.form.getAttribute('action') || '', document.baseURI).href; } catch (x) {}
  for (const b of Array.from(e.form.elements).filter((x) => x.hasAttribute('formaction'))) {
    try {
      const u = new URL(b.getAttribute('formaction'), document.baseURI);
      if (u.origin !== location.origin) return u.href;
    } catch (x) { return 'invalid:'; }
  }
  return action;
};
const ahDescribe = (e, selector) => {
  const kind = ahKind(e);
  if (!kind) return null;
  const labels = e.labels ? Array.from(e.labels).map((l) => l.textContent || '').join(' ').trim() : '';
  let aria = e.getAttribute('aria-label') || '';
  const by = e.getAttribute('aria-labelledby');
  if (by) {
    aria += ' ' + by.split(/\s+/).map((id) => { const n = document.getElementById(id); return n ? (n.textContent || '') : ''; }).join(' ');
  }
  return {
    selector: selector,
    tag: kind,
    inputType: kind === 'input' ? (e.type || 'text').toLowerCase() : (kind === 'select' ? 'select' : 'text'),
    name: e.getAttribute('name') || '',
    id: e.id || '',
    autocomplete: e.getAttribute('autocomplete') || '',
    label: labels,
    placeholder: e.getAttribute('placeholder') || '',
    ariaLabel: aria.trim(),
    title: e.getAttribute('title') || '',
    formAction: ahOtherOriginAction(e),
  };
};
const ahPath = (e) => {
  if (e.id && document.querySelectorAll('#' + CSS.escape(e.id)).length === 1) return '#' + CSS.escape(e.id);
  const parts = [];
  for (let n = e; n && n.nodeType === 1 && n !== document.documentElement; n = n.parentElement) {
    let index = 1;
    for (let s = n.previousElementSibling; s; s = s.previousElementSibling) if (s.tagName === n.tagName) index++;
    parts.unshift(n.tagName.toLowerCase() + ':nth-of-type(' + index + ')');
  }
  return 'html > ' + parts.join(' > ');
};
"#;

fn script(body: &str, argument: &Value) -> String {
    format!("(() => {{ {PRELUDE}\nconst arg = {argument};\n{body}\n}})()")
}

/// The largest message accepted from the browser. A reply of the page scripts
/// is a few KiB; anything near this bound is a browser gone wrong, and the
/// connection is closed rather than buffering without end. Read only by the
/// pipe reader, which is Unix-only.
#[cfg(unix)]
const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// What the reader task and the senders share.
#[derive(Default)]
struct Pending {
    /// The commands waiting for their reply, by number.
    waiting: std::sync::Mutex<HashMap<u64, oneshot::Sender<Value>>>,
    /// The browser's end of the pipe is gone: no reply will come.
    closed: AtomicBool,
}

// Both are the pipe reader's, which is Unix-only (`CdpConnection::open`).
#[cfg(unix)]
impl Pending {
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        // Dropping the senders wakes every waiting command with an error.
        if let Ok(mut waiting) = self.waiting.lock() {
            waiting.clear();
        }
    }

    /// Hand one raw message to the command it answers; events are dropped.
    fn dispatch(&self, raw: &[u8]) {
        let Ok(value) = serde_json::from_slice::<Value>(raw) else {
            return;
        };
        let Some(id) = value.get("id").and_then(Value::as_u64) else {
            return;
        };
        let sender = self.waiting.lock().ok().and_then(|mut waiting| waiting.remove(&id));
        if let Some(sender) = sender {
            let _ = sender.send(value);
        }
    }
}

/// Aborts the reader task when the connection is dropped (the reader is
/// Unix-only).
#[cfg(unix)]
struct AbortOnDrop(tokio::task::JoinHandle<()>);

#[cfg(unix)]
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// One DevTools connection over a browser's debugging pipe. Dropping it closes
/// the pipe, which ends a browser started with `--remote-debugging-pipe`.
pub struct CdpConnection {
    pending: Arc<Pending>,
    next_id: AtomicU64,
    #[cfg(unix)]
    commands: tokio::sync::Mutex<tokio::net::UnixStream>,
    #[cfg(unix)]
    _reader: AbortOnDrop,
}

impl std::fmt::Debug for CdpConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CdpConnection")
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

impl CdpConnection {
    /// Speak CDP over the server's ends of a debugging pipe
    /// ([`crate::browser::ServerPipeEnds`]): `commands` is written to the
    /// browser's file descriptor 3, `replies` is read from its file
    /// descriptor 4. Both are Unix stream sockets
    /// ([`crate::browser::debugging_pipe`]). Must be called inside a Tokio
    /// runtime (the reader is a task of it).
    #[cfg(unix)]
    pub fn open(ends: crate::browser::ServerPipeEnds) -> std::io::Result<Arc<Self>> {
        use tokio::io::AsyncReadExt;

        let stream = |fd: std::os::fd::OwnedFd| {
            let stream = std::os::unix::net::UnixStream::from(fd);
            stream.set_nonblocking(true)?;
            tokio::net::UnixStream::from_std(stream)
        };
        let commands = stream(ends.commands)?;
        let mut replies = stream(ends.replies)?;
        let pending = Arc::new(Pending::default());
        let reader = {
            let pending = Arc::clone(&pending);
            tokio::spawn(async move {
                let mut message = zeroize::Zeroizing::new(Vec::<u8>::new());
                let mut chunk = zeroize::Zeroizing::new(vec![0u8; 64 * 1024]);
                loop {
                    let read = match replies.read(&mut chunk[..]).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => read,
                    };
                    for &byte in &chunk[..read] {
                        if byte == 0 {
                            pending.dispatch(&message);
                            zeroize::Zeroize::zeroize(&mut *message);
                            message.clear();
                        } else {
                            message.push(byte);
                        }
                    }
                    if message.len() > MAX_MESSAGE_BYTES {
                        tracing::warn!("the surface browser sent an oversized message; closing");
                        break;
                    }
                }
                pending.close();
            })
        };
        Ok(Arc::new(Self {
            pending,
            next_id: AtomicU64::new(0),
            commands: tokio::sync::Mutex::new(commands),
            _reader: AbortOnDrop(reader),
        }))
    }

    /// Whether the browser's end of the pipe is gone (it exited or closed it).
    pub fn is_closed(&self) -> bool {
        self.pending.closed.load(Ordering::SeqCst)
    }

    /// Confirm that the browser behind this connection is out of reach of
    /// another process of the user before anything trusts the channel
    /// (APR-AREQ6, [`crate::nodump::confirm_surface_browser`]): the browser
    /// names its own process (`SystemInfo.getProcessInfo`, the entry of type
    /// `browser`,
    /// <https://chromedevtools.github.io/devtools-protocol/tot/SystemInfo/#method-getProcessInfo>),
    /// which must be non-dumpable and untraced. The server learns the pid
    /// this way because the daemon does not start the browser itself (`ah
    /// desktop login-session` does), and the server's ends are a socket pair
    /// it created, whose peer credentials name the daemon. Returns the pid.
    /// Off Linux nothing is checked and `0` is returned.
    pub async fn confirm_browser_non_dumpable(&self) -> Result<u32, DriverError> {
        if !cfg!(target_os = "linux") {
            return Ok(0);
        }
        let info = self.call(None, "SystemInfo.getProcessInfo", json!({})).await?;
        let pid = info["processInfo"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|process| process["type"] == "browser")
            .and_then(|process| process["id"].as_u64())
            .and_then(|pid| u32::try_from(pid).ok())
            .ok_or_else(|| {
                DriverError::Protocol("the browser did not name its own process".into())
            })?;
        crate::nodump::confirm_surface_browser(pid).map_err(DriverError::Exposed)?;
        Ok(pid)
    }

    /// Send `method` (to the flattened `session`, if any) and wait for its
    /// reply's `result`.
    pub async fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, DriverError> {
        self.call_within(session, method, params, COMMAND_TIMEOUT).await
    }

    /// [`Self::call`], waiting at most `timeout` for the reply.
    async fn call_within(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, DriverError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        // Only the method is traced: the parameters may carry a value.
        tracing::trace!(method, id, "surface command");
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = Value::String(session.to_string());
        }
        let mut bytes = zeroize::Zeroizing::new(serde_json::to_vec(&message).map_err(|error| {
            DriverError::Protocol(format!("{method}: unserializable command: {error}"))
        })?);
        drop(message);
        bytes.push(0);

        let (sender, receiver) = oneshot::channel();
        {
            let mut waiting =
                self.pending.waiting.lock().map_err(|_| {
                    DriverError::Connect("the surface connection is poisoned".into())
                })?;
            if self.is_closed() {
                return Err(DriverError::Connect(
                    "the surface browser closed its debugging pipe".into(),
                ));
            }
            waiting.insert(id, sender);
        }
        let outcome = tokio::time::timeout(timeout, async {
            self.write(&bytes).await?;
            receiver.await.map_err(|_| {
                DriverError::Connect("the surface browser closed its debugging pipe".into())
            })
        })
        .await;
        let reply = match outcome {
            Ok(reply) => reply,
            Err(_) => {
                if let Ok(mut waiting) = self.pending.waiting.lock() {
                    waiting.remove(&id);
                }
                return Err(DriverError::Timeout);
            }
        };
        let reply = match reply {
            Ok(reply) => reply,
            Err(error) => {
                if let Ok(mut waiting) = self.pending.waiting.lock() {
                    waiting.remove(&id);
                }
                return Err(error);
            }
        };
        if let Some(error) = reply.get("error") {
            return Err(DriverError::Protocol(format!(
                "{method}: {}",
                error["message"].as_str().unwrap_or("error")
            )));
        }
        Ok(reply.get("result").cloned().unwrap_or(Value::Null))
    }

    #[cfg(unix)]
    async fn write(&self, bytes: &[u8]) -> Result<(), DriverError> {
        use tokio::io::AsyncWriteExt;
        let mut commands = self.commands.lock().await;
        commands.write_all(bytes).await.map_err(|error| {
            DriverError::Connect(format!("the surface browser's debugging pipe: {error}"))
        })
    }

    #[cfg(not(unix))]
    async fn write(&self, _bytes: &[u8]) -> Result<(), DriverError> {
        Err(DriverError::Connect(
            "the debugging pipe of a surface browser needs a Unix host".into(),
        ))
    }
}

/// A driver for the first page of one browser, over its debugging pipe.
/// Clones share the connection and the page session.
#[derive(Clone, Debug)]
pub struct CdpPageDriver {
    connection: Arc<CdpConnection>,
    session: String,
}

impl CdpPageDriver {
    /// Attach to the first page target of the browser behind `connection`,
    /// waiting up to `wait` for the browser to open one (a browser that was
    /// just started opens its first page shortly after).
    pub async fn attach(
        connection: Arc<CdpConnection>,
        wait: Duration,
    ) -> Result<Self, DriverError> {
        Self::attach_within(connection, wait, COMMAND_TIMEOUT).await
    }

    /// [`Self::attach`], with `command_timeout` for each command once the
    /// browser answers.
    async fn attach_within(
        connection: Arc<CdpConnection>,
        wait: Duration,
        command_timeout: Duration,
    ) -> Result<Self, DriverError> {
        let deadline = tokio::time::Instant::now() + wait;
        let target = loop {
            // A browser that was just started answers its first command only
            // once it is up, which on a loaded host can take longer than one
            // command may: the browser has the whole of `wait` for it.
            let budget = deadline
                .saturating_duration_since(tokio::time::Instant::now())
                .max(command_timeout);
            let targets =
                connection.call_within(None, "Target.getTargets", json!({}), budget).await?;
            let page = targets["targetInfos"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|target| target["type"] == "page")
                .and_then(|target| target["targetId"].as_str())
                .map(str::to_string);
            if let Some(page) = page {
                break page;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(DriverError::Connect(
                    "the browser has no page target".into(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        let attached = connection
            .call_within(
                None,
                "Target.attachToTarget",
                json!({ "targetId": target, "flatten": true }),
                command_timeout,
            )
            .await?;
        let session = attached["sessionId"]
            .as_str()
            .ok_or_else(|| DriverError::Protocol("the page session has no id".into()))?
            .to_string();
        Ok(Self {
            connection,
            session,
        })
    }

    /// Whether the browser behind this driver has gone.
    pub fn is_closed(&self) -> bool {
        self.connection.is_closed()
    }

    /// Send `method` to the page and wait for its response.
    async fn call(&mut self, method: &str, params: Value) -> Result<Value, DriverError> {
        self.connection.call(Some(&self.session), method, params).await
    }

    /// Run a page script and return its JSON value.
    async fn evaluate(&mut self, expression: String) -> Result<Value, DriverError> {
        let result = self
            .call(
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true, "awaitPromise": false }),
            )
            .await?;
        if result.get("exceptionDetails").is_some() {
            return Err(DriverError::Protocol("the page script failed".into()));
        }
        Ok(result["result"]["value"].clone())
    }

    /// Resolve a script result `{error: …}` into the driver's errors.
    fn lookup_error(selector: &str, value: &Value) -> Option<DriverError> {
        match value["error"].as_str()? {
            "none" => Some(DriverError::NoSuchElement(selector.to_string())),
            "many" => Some(DriverError::AmbiguousSelector {
                selector: selector.to_string(),
                count: value["count"].as_u64().unwrap_or(2) as usize,
            }),
            "invalid" => Some(DriverError::InvalidSelector(selector.to_string())),
            "not-a-field" => Some(DriverError::NotAField(selector.to_string())),
            "changed" => Some(DriverError::FieldChanged(selector.to_string())),
            "no-option" => Some(DriverError::NoSuchOption(selector.to_string())),
            other => Some(DriverError::Protocol(format!(
                "the page script reported '{other}'"
            ))),
        }
    }

    async fn wait_until_loaded(&mut self) -> Result<(), DriverError> {
        let deadline = tokio::time::Instant::now() + COMMAND_TIMEOUT;
        loop {
            let state = self.evaluate("document.readyState".into()).await?;
            if state == "complete" {
                return Ok(());
            }
            if tokio::time::Instant::now() > deadline {
                return Err(DriverError::Timeout);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[cfg(feature = "test-support")]
impl CdpPageDriver {
    /// The current value of the control `selector` names, read straight from
    /// the page, for a test that must see what the page holds. Not part of the
    /// production driver: an agent's action can never read a value.
    pub async fn peek_value(&mut self, selector: &str) -> Result<String, DriverError> {
        let body = "const r = ahOne(arg); if (!r.element) return r; return { value: r.element.value === undefined ? (r.element.textContent || '') : r.element.value };";
        let value = self.evaluate(script(body, &json!(selector))).await?;
        if let Some(error) = Self::lookup_error(selector, &value) {
            return Err(error);
        }
        Ok(value["value"].as_str().unwrap_or_default().to_string())
    }
}

#[async_trait]
impl PageDriver for CdpPageDriver {
    async fn url(&mut self) -> Result<String, DriverError> {
        self.evaluate("location.href".into())
            .await?
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| DriverError::Protocol("the page has no address".into()))
    }

    async fn navigate(&mut self, url: &str) -> Result<(), DriverError> {
        let result = self.call("Page.navigate", json!({ "url": url })).await?;
        if let Some(text) = result["errorText"].as_str() {
            return Err(DriverError::Protocol(format!("navigation failed: {text}")));
        }
        // The old document may still answer for a moment after the command.
        tokio::time::sleep(Duration::from_millis(100)).await;
        self.wait_until_loaded().await
    }

    async fn fields(&mut self) -> Result<Vec<FieldDescriptor>, DriverError> {
        let body = r#"
          const skip = new Set(['hidden', 'submit', 'button', 'image', 'reset', 'checkbox', 'radio', 'file']);
          const out = [];
          for (const e of document.querySelectorAll('input, textarea, select, [contenteditable]')) {
            if (e.tagName.toLowerCase() === 'input' && skip.has((e.type || 'text').toLowerCase())) continue;
            const d = ahDescribe(e, ahPath(e));
            if (d) out.push(d);
          }
          return out;
        "#;
        let value = self.evaluate(script(body, &Value::Null)).await?;
        serde_json::from_value(value)
            .map_err(|error| DriverError::Protocol(format!("the field list is malformed: {error}")))
    }

    async fn describe(&mut self, selector: &str) -> Result<FieldDescriptor, DriverError> {
        let body = r#"
          const r = ahOne(arg);
          if (!r.element) return r;
          const d = ahDescribe(r.element, arg);
          return d || { error: 'not-a-field' };
        "#;
        let value = self.evaluate(script(body, &json!(selector))).await?;
        if let Some(error) = Self::lookup_error(selector, &value) {
            return Err(error);
        }
        serde_json::from_value(value)
            .map_err(|error| DriverError::Protocol(format!("the field is malformed: {error}")))
    }

    async fn click_target(&mut self, selector: &str) -> Result<ClickTarget, DriverError> {
        let body = r#"
          const r = ahOne(arg);
          if (!r.element) return r;
          const e = r.element;
          const tag = e.tagName.toLowerCase();
          const type = (e.type || '').toLowerCase();
          const submits = !!e.form && ((tag === 'button' && (type === 'submit' || type === '')) ||
            (tag === 'input' && (type === 'submit' || type === 'image')));
          const fields = [];
          if (submits) {
            for (const c of e.form.elements) {
              const d = ahDescribe(c, '');
              if (d) fields.push(d);
            }
          }
          return { tag: tag, submitsForm: submits, formFields: fields };
        "#;
        let value = self.evaluate(script(body, &json!(selector))).await?;
        if let Some(error) = Self::lookup_error(selector, &value) {
            return Err(error);
        }
        serde_json::from_value(value).map_err(|error| {
            DriverError::Protocol(format!("the click target is malformed: {error}"))
        })
    }

    async fn click(&mut self, selector: &str) -> Result<(), DriverError> {
        let body = r#"
          const r = ahOne(arg);
          if (!r.element) return r;
          r.element.scrollIntoView({ block: 'center', inline: 'center' });
          const b = r.element.getBoundingClientRect();
          return { x: b.left + b.width / 2, y: b.top + b.height / 2 };
        "#;
        let point = self.evaluate(script(body, &json!(selector))).await?;
        if let Some(error) = Self::lookup_error(selector, &point) {
            return Err(error);
        }
        let (x, y) = (
            point["x"].as_f64().unwrap_or(0.0),
            point["y"].as_f64().unwrap_or(0.0),
        );
        for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
            self.call(
                "Input.dispatchMouseEvent",
                json!({ "type": kind, "x": x, "y": y, "button": "left", "clickCount": 1 }),
            )
            .await?;
        }
        // A click may start a navigation; let the page settle.
        tokio::time::sleep(Duration::from_millis(100)).await;
        self.wait_until_loaded().await
    }

    async fn set_value(
        &mut self,
        selector: &str,
        value: &str,
        expected: &FieldDescriptor,
    ) -> Result<(), DriverError> {
        // One script: re-read the control, give up unless it is the control the
        // guard classified (every property equal), then set the value with the native setter (so a
        // framework that tracks the value sees it) and fire the events a typed
        // value fires. Nothing runs between the check and the set.
        let body = r#"
          const r = ahOne(arg.selector);
          if (!r.element) return r;
          const e = r.element;
          const now = ahDescribe(e, arg.selector);
          if (!now) return { error: 'not-a-field' };
          for (const key of Object.keys(now)) {
            if (now[key] !== arg.expected[key]) return { error: 'changed' };
          }
          const tag = now.tag;
          if (tag === 'select') {
            const wanted = String(arg.value).trim().toLowerCase();
            const option = Array.from(e.options).find((o) =>
              o.value.trim().toLowerCase() === wanted || (o.textContent || '').trim().toLowerCase() === wanted);
            if (!option) return { error: 'no-option' };
            e.value = option.value;
          } else if (tag === 'contenteditable') {
            e.textContent = arg.value;
          } else {
            const proto = tag === 'textarea' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
            Object.getOwnPropertyDescriptor(proto, 'value').set.call(e, arg.value);
          }
          e.dispatchEvent(new Event('input', { bubbles: true }));
          e.dispatchEvent(new Event('change', { bubbles: true }));
          return { ok: true };
        "#;
        let argument = json!({ "selector": selector, "value": value, "expected": expected });
        let outcome = self.evaluate(script(body, &argument)).await?;
        match Self::lookup_error(selector, &outcome) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A browser on the far end of a real debugging pipe that answers its
    /// first command only after `first_reply_after` (it is still starting),
    /// then each at once: one page target, and its session.
    #[cfg(unix)]
    fn slow_starting_browser(first_reply_after: Duration) -> Arc<CdpConnection> {
        use std::io::{BufRead, Write};
        let (browser, server) = crate::browser::debugging_pipe().expect("the pipe");
        let (browser_reads, browser_writes) = browser.into_fds();
        let browser_reads = std::fs::File::from(browser_reads);
        let mut browser_writes = std::fs::File::from(browser_writes);
        std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(browser_reads);
            let mut first = true;
            loop {
                let mut raw = Vec::new();
                match reader.read_until(0, &mut raw) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {}
                }
                raw.pop();
                let command: Value = serde_json::from_slice(&raw).expect("a command");
                if std::mem::take(&mut first) {
                    std::thread::sleep(first_reply_after);
                }
                let result = match command["method"].as_str() {
                    Some("Target.getTargets") => {
                        json!({ "targetInfos": [{ "type": "page", "targetId": "T1" }] })
                    }
                    Some("Target.attachToTarget") => json!({ "sessionId": "S1" }),
                    _ => json!({}),
                };
                let mut reply =
                    serde_json::to_vec(&json!({ "id": command["id"], "result": result }))
                        .expect("a reply");
                reply.push(0);
                if browser_writes.write_all(&reply).is_err() {
                    return;
                }
            }
        });
        CdpConnection::open(server).expect("the connection")
    }

    /// A browser that takes longer to start than one command may take still
    /// gets attached within the attach's own wait (the surface's
    /// `ATTACH_WAIT`), rather than failing at the first command's timeout.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_browser_slower_to_start_than_one_command_is_attached_within_the_wait() {
        let connection = slow_starting_browser(Duration::from_millis(600));
        let driver = CdpPageDriver::attach_within(
            connection,
            Duration::from_secs(5),
            Duration::from_millis(200),
        )
        .await
        .expect("attached within the wait");
        assert_eq!(driver.session, "S1");

        // A browser that never answers within the wait still fails.
        let connection = slow_starting_browser(Duration::from_secs(3));
        let refused = CdpPageDriver::attach_within(
            connection,
            Duration::from_millis(500),
            Duration::from_millis(200),
        )
        .await;
        assert!(
            matches!(refused, Err(DriverError::Timeout)),
            "{:?}",
            refused.map(|driver| driver.session)
        );
    }

    #[test]
    fn a_script_carries_its_argument_as_json_never_as_code() {
        let tricky = json!("'); alert(1); ('");
        let text = script("return arg;", &tricky);
        assert!(
            text.contains(r#"const arg = "'); alert(1); ('";"#),
            "{text}"
        );
    }

    /// A stand-in for the browser's side of the pipe: it answers every command
    /// with `{"id": n, "result": {"echo": method}}`, after an unrelated event and
    /// out of order for the second command, then closes its pipe after
    /// `answers` commands.
    #[cfg(unix)]
    fn fake_browser(
        browser: crate::browser::ChildPipeEnds,
        answers: usize,
    ) -> std::thread::JoinHandle<Vec<Value>> {
        use std::io::{BufRead, Write};
        let (reads, writes) = browser.into_fds();
        std::thread::spawn(move || {
            let mut input = std::io::BufReader::new(std::fs::File::from(reads));
            let mut output = std::fs::File::from(writes);
            let mut seen = Vec::new();
            let mut held: Option<Value> = None;
            for _ in 0..answers {
                let mut raw = Vec::new();
                if input.read_until(0, &mut raw).unwrap_or(0) == 0 {
                    break;
                }
                raw.pop();
                let command: Value = serde_json::from_slice(&raw).expect("a JSON command");
                seen.push(command.clone());
                let reply = json!({ "id": command["id"], "result": { "echo": command["method"] } });
                output
                    .write_all(b"{\"method\":\"Page.loadEventFired\",\"params\":{}}\0")
                    .unwrap();
                if command["method"] == "First" {
                    // Hold the first reply back until the second is answered.
                    held = Some(reply);
                    continue;
                }
                output.write_all(&serde_json::to_vec(&reply).unwrap()).unwrap();
                output.write_all(b"\0").unwrap();
                if let Some(first) = held.take() {
                    output.write_all(&serde_json::to_vec(&first).unwrap()).unwrap();
                    output.write_all(b"\0").unwrap();
                }
            }
            seen
        })
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn replies_reach_their_commands_by_number_and_a_closed_pipe_fails_the_next_command() {
        let (browser, server) = crate::browser::debugging_pipe().expect("pipe");
        let fake = fake_browser(browser, 2);
        let connection = CdpConnection::open(server).expect("open");
        let (first, second) = tokio::join!(connection.call(None, "First", json!({})), async {
            // Sent after the first, answered before it.
            tokio::time::sleep(Duration::from_millis(50)).await;
            connection.call(Some("S1"), "Second", json!({ "x": 1 })).await
        });
        assert_eq!(first.unwrap()["echo"], "First");
        assert_eq!(second.unwrap()["echo"], "Second");
        let seen = fake.join().unwrap();
        assert_eq!(
            seen[1]["sessionId"], "S1",
            "a session command names its session"
        );
        assert!(seen[0].get("sessionId").is_none());
        // The fake browser has closed its end.
        for _ in 0..100 {
            if connection.is_closed() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(connection.is_closed());
        let error = connection.call(None, "Third", json!({})).await.unwrap_err();
        assert!(matches!(error, DriverError::Connect(_)), "{error:?}");
    }
}
