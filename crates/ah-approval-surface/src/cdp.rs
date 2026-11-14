// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A [`PageDriver`] over the Chrome DevTools Protocol
//! (<https://chromedevtools.github.io/devtools-protocol/>), for the Chromium
//! that hosts an approval request's surface.
//!
//! The protocol is JSON over a WebSocket: the driver finds the page target on
//! the browser's debugging port (`GET /json/list`), opens its WebSocket and
//! sends numbered commands, waiting for the response with the same number
//! (events in between are ignored). Everything that reads or changes the page
//! is one `Runtime.evaluate` of a script this module owns, which receives its
//! arguments JSON-encoded; none of them takes script text from a caller.
//!
//! Nothing here logs a command's parameters: a value being set travels in one,
//! and the log of a surface must stay free of it. Only the method name is
//! traced.

use std::time::Duration;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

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

/// A driver for the page of one browser, over its debugging port.
pub struct CdpPageDriver {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
}

impl CdpPageDriver {
    /// Connect to the first page target of the browser whose debugging port is
    /// `port` on the loopback interface.
    pub async fn connect(port: u16) -> Result<Self, DriverError> {
        let body = tokio::time::timeout(COMMAND_TIMEOUT, http_get(port, "/json/list"))
            .await
            .map_err(|_| DriverError::Timeout)??;
        let targets: Vec<Value> = serde_json::from_str(&body).map_err(|error| {
            DriverError::Protocol(format!("the target list is not JSON: {error}"))
        })?;
        let url = targets
            .iter()
            .filter(|t| t["type"] == "page")
            .filter_map(|t| t["webSocketDebuggerUrl"].as_str())
            .next()
            .ok_or_else(|| DriverError::Connect("the browser has no page target".into()))?
            .to_string();
        // The target list names the host the browser was reached by; the driver
        // only ever talks to the loopback port it was given.
        let url = rewrite_to_loopback(&url, port)?;
        let (socket, _) =
            tokio::time::timeout(COMMAND_TIMEOUT, tokio_tungstenite::connect_async(url))
                .await
                .map_err(|_| DriverError::Timeout)?
                .map_err(|error| DriverError::Connect(error.to_string()))?;
        Ok(Self { socket, next_id: 0 })
    }

    /// Send `method` and wait for its response.
    async fn call(&mut self, method: &str, params: Value) -> Result<Value, DriverError> {
        self.next_id += 1;
        let id = self.next_id;
        // Only the method is traced: the parameters may carry a value.
        tracing::trace!(method, id, "surface command");
        let message = json!({ "id": id, "method": method, "params": params }).to_string();
        self.socket
            .send(Message::text(message))
            .await
            .map_err(|error| DriverError::Connect(error.to_string()))?;
        let wait = async {
            while let Some(frame) = self.socket.next().await {
                let frame = frame.map_err(|error| DriverError::Connect(error.to_string()))?;
                let Message::Text(text) = frame else { continue };
                let Ok(value) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if value["id"] == id {
                    if let Some(error) = value.get("error") {
                        return Err(DriverError::Protocol(format!(
                            "{method}: {}",
                            error["message"].as_str().unwrap_or("error")
                        )));
                    }
                    return Ok(value["result"].clone());
                }
            }
            Err(DriverError::Connect(
                "the browser closed the connection".into(),
            ))
        };
        tokio::time::timeout(COMMAND_TIMEOUT, wait)
            .await
            .map_err(|_| DriverError::Timeout)?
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

/// A minimal HTTP/1.1 GET over a loopback TCP connection. The browser keeps
/// the connection open after answering, so the body is read by its
/// `Content-Length`, not to the end of the stream.
async fn http_get(port: u16, path: &str) -> Result<String, DriverError> {
    use tokio::io::AsyncBufReadExt;
    let stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .map_err(|error| DriverError::Connect(error.to_string()))?;
    let mut reader = tokio::io::BufReader::new(stream);
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    reader
        .get_mut()
        .write_all(request.as_bytes())
        .await
        .map_err(|error| DriverError::Connect(error.to_string()))?;
    let mut status = String::new();
    reader
        .read_line(&mut status)
        .await
        .map_err(|error| DriverError::Connect(error.to_string()))?;
    if !(status.starts_with("HTTP/1.1 200") || status.starts_with("HTTP/1.0 200")) {
        return Err(DriverError::Protocol(format!(
            "the browser answered {}",
            status.trim()
        )));
    }
    let mut length = None;
    loop {
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .await
            .map_err(|error| DriverError::Connect(error.to_string()))?;
        if read == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                length = value.trim().parse::<usize>().ok();
            }
        }
    }
    let length = length.filter(|length| *length <= 4 * 1024 * 1024).ok_or_else(|| {
        DriverError::Protocol("the browser's answer has no usable Content-Length".into())
    })?;
    let mut body = vec![0u8; length];
    reader
        .read_exact(&mut body)
        .await
        .map_err(|error| DriverError::Connect(error.to_string()))?;
    Ok(String::from_utf8_lossy(&body).to_string())
}

/// `ws://<anything>/devtools/page/<id>` as `ws://127.0.0.1:<port>/devtools/page/<id>`.
fn rewrite_to_loopback(url: &str, port: u16) -> Result<String, DriverError> {
    let parsed = url::Url::parse(url).map_err(|error| {
        DriverError::Protocol(format!("the target's address is not a URL: {error}"))
    })?;
    if parsed.scheme() != "ws" {
        return Err(DriverError::Protocol(
            "the target's address is not a ws:// URL".into(),
        ));
    }
    Ok(format!("ws://127.0.0.1:{port}{}", parsed.path()))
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

    #[test]
    fn the_target_address_is_pinned_to_the_loopback_port() {
        assert_eq!(
            rewrite_to_loopback("ws://evil.example.test:1/devtools/page/AB12", 9222).unwrap(),
            "ws://127.0.0.1:9222/devtools/page/AB12"
        );
        assert!(rewrite_to_loopback("wss://x/devtools/page/AB12", 9222).is_err());
        assert!(rewrite_to_loopback("not a url", 9222).is_err());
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
}
