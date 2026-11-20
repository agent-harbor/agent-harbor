// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the built-in connectors share: argument checking, the bearer
//! credential, request sending with status mapping, query encoding, the
//! idempotency-key rule, and (for the marketing and CRM connectors, M5) a
//! JSON API client and the write-result shape.

use std::fmt;

use reqwest::{Method, RequestBuilder};
use serde_json::{Map, Value, json};

use crate::handler::{ToolDefinition, ToolError, ToolOutput};
use crate::http::{HttpError, SaasHttpClient};

/// A `tools/list` entry.
pub(crate) fn tool(name: &str, description: &str, input_schema: Value) -> ToolDefinition {
    ToolDefinition {
        name: name.to_string(),
        description: description.to_string(),
        input_schema,
    }
}

/// An object schema with `properties`, the `required` keys, and no other key
/// accepted.
pub(crate) fn object_schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

/// The schema of a provider object id argument ([`Args::req_id`]).
pub(crate) fn id_schema(description: &str) -> Value {
    json!({"type": "string", "pattern": ID_PATTERN, "maxLength": MAX_ID_LEN, "description": description})
}

/// The schema of a `YYYY-MM-DD` date argument.
pub(crate) fn date_schema(description: &str) -> Value {
    json!({"type": "string", "format": "date", "description": description})
}

/// The schema of a USD amount argument ([`Args::req_usd_cents`]).
pub(crate) fn usd_schema(description: &str) -> Value {
    json!({
        "type": ["number", "string"],
        "description": format!("{description} In US dollars, at most two decimal places, greater than zero."),
    })
}

/// The schema of a page-size argument.
pub(crate) fn limit_schema(max: u32, default: u32) -> Value {
    json!({"type": "integer", "minimum": 1, "maximum": max, "default": default})
}

/// The JSON Schema `pattern` of [`is_object_id`].
pub(crate) const ID_PATTERN: &str = "^[A-Za-z0-9_-]+$";

/// The longest provider object id accepted.
pub(crate) const MAX_ID_LEN: usize = 255;

/// Whether `id` can be placed in a request path segment as is: ASCII
/// letters, digits, `_` and `-`, 1 to [`MAX_ID_LEN`] bytes. Every provider id
/// these connectors handle fits (`ch_3MmlLr…`, QuickBooks' numeric ids, Xero
/// and Mercury UUIDs, Brex `dpacc_…`), and nothing that could add a segment,
/// a query or a fragment does.
pub(crate) fn is_object_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_LEN
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArguments(message.into())
}

/// A tool call's arguments, checked against the keys the tool accepts.
pub(crate) struct Args<'a> {
    map: &'a Map<String, Value>,
}

impl<'a> Args<'a> {
    /// Refuse any key outside `allowed` (the schemas say
    /// `additionalProperties: false`, and a misspelled filter silently
    /// ignored would return the wrong records).
    pub(crate) fn new(map: &'a Map<String, Value>, allowed: &[&str]) -> Result<Self, ToolError> {
        if let Some(key) = map.keys().find(|key| !allowed.contains(&key.as_str())) {
            return Err(invalid(format!(
                "unknown argument `{key}` (accepted: {})",
                if allowed.is_empty() {
                    "none".to_string()
                } else {
                    allowed.join(", ")
                }
            )));
        }
        Ok(Self { map })
    }

    pub(crate) fn opt_str(&self, key: &str) -> Result<Option<&'a str>, ToolError> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.as_str())),
            Some(_) => Err(invalid(format!("`{key}` must be a string"))),
        }
    }

    pub(crate) fn req_str(&self, key: &str) -> Result<&'a str, ToolError> {
        self.opt_str(key)?
            .filter(|text| !text.trim().is_empty())
            .ok_or_else(|| invalid(format!("`{key}` is required")))
    }

    /// A free-text argument of at most `max` characters.
    pub(crate) fn opt_text(&self, key: &str, max: usize) -> Result<Option<&'a str>, ToolError> {
        let text = self.opt_str(key)?;
        if let Some(text) = text {
            if text.chars().count() > max {
                return Err(invalid(format!("`{key}` is longer than {max} characters")));
            }
            if text.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
                return Err(invalid(format!("`{key}` contains control characters")));
            }
        }
        Ok(text)
    }

    /// A required, non-blank free-text argument of at most `max` characters.
    pub(crate) fn req_text(&self, key: &str, max: usize) -> Result<&'a str, ToolError> {
        self.opt_text(key, max)?
            .filter(|text| !text.trim().is_empty())
            .ok_or_else(|| invalid(format!("`{key}` is required")))
    }

    /// A non-empty array of at most `max` strings, or `None` when absent.
    pub(crate) fn opt_strings(
        &self,
        key: &str,
        max: usize,
    ) -> Result<Option<Vec<&'a str>>, ToolError> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Array(items)) if !items.is_empty() && items.len() <= max => items
                .iter()
                .map(|item| {
                    item.as_str()
                        .ok_or_else(|| invalid(format!("each `{key}` entry must be a string")))
                })
                .collect::<Result<Vec<_>, _>>()
                .map(Some),
            Some(_) => Err(invalid(format!(
                "`{key}` must be an array of 1 to {max} strings"
            ))),
        }
    }

    pub(crate) fn opt_id(&self, key: &str) -> Result<Option<&'a str>, ToolError> {
        let id = self.opt_str(key)?;
        match id {
            Some(id) if !is_object_id(id) => Err(invalid(format!(
                "`{key}` must be a provider id (letters, digits, `_` and `-`, at most \
                 {MAX_ID_LEN} characters)"
            ))),
            other => Ok(other),
        }
    }

    pub(crate) fn req_id(&self, key: &str) -> Result<&'a str, ToolError> {
        self.opt_id(key)?.ok_or_else(|| invalid(format!("`{key}` is required")))
    }

    /// One of `allowed`, exactly as spelled.
    pub(crate) fn opt_enum(
        &self,
        key: &str,
        allowed: &[&'static str],
    ) -> Result<Option<&'static str>, ToolError> {
        match self.opt_str(key)? {
            None => Ok(None),
            Some(value) => {
                allowed.iter().copied().find(|known| *known == value).map(Some).ok_or_else(|| {
                    invalid(format!("`{key}` must be one of {}", allowed.join(", ")))
                })
            }
        }
    }

    pub(crate) fn opt_u64(&self, key: &str, min: u64, max: u64) -> Result<Option<u64>, ToolError> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => match value.as_u64() {
                Some(number) if (min..=max).contains(&number) => Ok(Some(number)),
                _ => Err(invalid(format!(
                    "`{key}` must be an integer from {min} to {max}"
                ))),
            },
        }
    }

    /// A page size from 1 to `max`, `default` when absent.
    pub(crate) fn limit(&self, key: &str, default: u32, max: u32) -> Result<u32, ToolError> {
        Ok(self.opt_u64(key, 1, u64::from(max))?.map_or(default, |n| n as u32))
    }

    pub(crate) fn opt_bool(&self, key: &str) -> Result<Option<bool>, ToolError> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(flag)) => Ok(Some(*flag)),
            Some(_) => Err(invalid(format!("`{key}` must be a boolean"))),
        }
    }

    /// A calendar date in the `YYYY-MM-DD` form every provider here accepts.
    pub(crate) fn opt_date(&self, key: &str) -> Result<Option<chrono::NaiveDate>, ToolError> {
        match self.opt_str(key)? {
            None => Ok(None),
            Some(text) => {
                // `%Y` alone would accept a five-digit year; require the exact form.
                let shaped = text.len() == 10
                    && text.bytes().enumerate().all(|(i, b)| {
                        if i == 4 || i == 7 {
                            b == b'-'
                        } else {
                            b.is_ascii_digit()
                        }
                    });
                let date = shaped
                    .then(|| chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").ok())
                    .flatten();
                date.map(Some).ok_or_else(|| {
                    invalid(format!("`{key}` must be a date in the form YYYY-MM-DD"))
                })
            }
        }
    }

    pub(crate) fn req_date(&self, key: &str) -> Result<chrono::NaiveDate, ToolError> {
        self.opt_date(key)?.ok_or_else(|| invalid(format!("`{key}` is required")))
    }

    /// A non-empty array of at most `max` objects.
    pub(crate) fn req_objects(
        &self,
        key: &str,
        max: usize,
    ) -> Result<Vec<&'a Map<String, Value>>, ToolError> {
        let Some(Value::Array(items)) = self.map.get(key) else {
            return Err(invalid(format!("`{key}` must be an array of objects")));
        };
        if items.is_empty() || items.len() > max {
            return Err(invalid(format!(
                "`{key}` must hold from 1 to {max} entries"
            )));
        }
        items
            .iter()
            .map(|item| {
                item.as_object()
                    .ok_or_else(|| invalid(format!("each `{key}` entry must be an object")))
            })
            .collect()
    }

    /// A positive USD amount, as integer cents ([`usd_to_cents`]).
    pub(crate) fn req_usd_cents(&self, key: &str) -> Result<i64, ToolError> {
        let value = self.map.get(key).ok_or_else(|| invalid(format!("`{key}` is required")))?;
        usd_to_cents(value).map_err(|reason| invalid(format!("`{key}` {reason}")))
    }

    /// The raw value of `key`.
    pub(crate) fn raw(&self, key: &str) -> Option<&'a Value> {
        self.map.get(key)
    }

    /// An opaque page token a provider issued (Google's `nextPageToken`):
    /// 1 to [`MAX_PAGE_TOKEN_LEN`] printable ASCII characters other than a
    /// space. It only ever travels percent-encoded in a query, so it cannot
    /// change the request's path.
    pub(crate) fn opt_page_token(&self, key: &str) -> Result<Option<&'a str>, ToolError> {
        match self.opt_str(key)? {
            Some(token)
                if token.is_empty()
                    || token.len() > MAX_PAGE_TOKEN_LEN
                    || !token.bytes().all(|b| b.is_ascii_graphic()) =>
            {
                Err(invalid(format!(
                    "`{key}` must be the page token a previous call returned"
                )))
            }
            other => Ok(other),
        }
    }
}

/// The longest opaque page token accepted ([`Args::opt_page_token`]).
pub(crate) const MAX_PAGE_TOKEN_LEN: usize = 4096;

/// The schema of an opaque page token argument ([`Args::opt_page_token`]).
pub(crate) fn page_token_schema(description: &str) -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": MAX_PAGE_TOKEN_LEN, "pattern": "^[!-~]+$", "description": description})
}

/// The largest USD amount a write tool accepts (one billion dollars), which
/// keeps every cents value far inside the integer range of a JSON number.
pub(crate) const MAX_USD_CENTS: i64 = 100_000_000_000;

/// A positive US-dollar amount, given as a JSON number or a decimal string
/// (`150`, `150.5`, `"150.25"`), as integer cents. No exponent, no more than
/// two decimal places, no sign: an amount the approver saw is the amount sent,
/// with no rounding in between.
pub(crate) fn usd_to_cents(value: &Value) -> Result<i64, &'static str> {
    let text = match value {
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.trim().to_string(),
        _ => return Err("must be a number or a decimal string"),
    };
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    // serde_json prints a float with an integral value as `150.0`.
    let fraction = if fraction.len() > 2 && fraction[2..].bytes().all(|b| b == b'0') {
        &fraction[..2]
    } else {
        fraction
    };
    let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty() || whole.len() > 12 || !digits(whole) || !digits(fraction) {
        return Err("must be a plain decimal amount (digits, an optional point and two decimals)");
    }
    if fraction.len() > 2 {
        return Err("has more than two decimal places");
    }
    let whole: i64 = whole.parse().map_err(|_| "is out of range")?;
    let cents = match fraction.len() {
        0 => 0,
        1 => fraction.parse::<i64>().map_err(|_| "is out of range")? * 10,
        _ => fraction.parse::<i64>().map_err(|_| "is out of range")?,
    };
    let total = whole
        .checked_mul(100)
        .and_then(|w| w.checked_add(cents))
        .ok_or("is out of range")?;
    if total <= 0 {
        return Err("must be greater than zero");
    }
    if total > MAX_USD_CENTS {
        return Err("exceeds the largest amount a write tool accepts");
    }
    Ok(total)
}

/// `cents` as a decimal string (`15025` is `"150.25"`).
pub(crate) fn cents_to_decimal(cents: i64) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let magnitude = cents.unsigned_abs();
    format!("{sign}{}.{:02}", magnitude / 100, magnitude % 100)
}

/// `cents` as a JSON number in dollars (`15025` is `150.25`), for the
/// providers whose JSON bodies take decimal amounts. Exact for every amount
/// up to [`MAX_USD_CENTS`]: the shortest representation of the nearest
/// double is the two-decimal text.
pub(crate) fn cents_to_json_number(cents: i64) -> Value {
    serde_json::from_str(&cents_to_decimal(cents)).unwrap_or(Value::Null)
}

/// The key under which an approved call's executor passes the proposal id to a
/// write function, and under which the provider deduplicates the request.
///
/// 1 to 50 ASCII letters, digits, `_` and `-`: the form a proposal id has
/// (`prop_01JD…`), and within every provider's limit (Stripe's
/// `Idempotency-Key` takes 255 characters, Xero's 128, QuickBooks' `requestid`
/// 50).
pub(crate) fn check_idempotency_key(key: &str) -> Result<(), ToolError> {
    if key.is_empty()
        || key.len() > 50
        || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(invalid(
            "the idempotency key must be 1 to 50 ASCII letters, digits, `_` or `-`",
        ));
    }
    Ok(())
}

/// A query string from `pairs`, each value percent-encoded per RFC 3986
/// (unreserved characters kept, everything else `%XX`, a space `%20`), keys
/// likewise. Empty when there are no pairs, else starting with `?`.
/// <https://www.rfc-editor.org/rfc/rfc3986#section-2.3>
pub(crate) fn query(pairs: &[(&str, String)]) -> String {
    if pairs.is_empty() {
        return String::new();
    }
    let encoded: Vec<String> = pairs
        .iter()
        .map(|(key, value)| format!("{}={}", percent_encode(key), percent_encode(value)))
        .collect();
    format!("?{}", encoded.join("&"))
}

/// An `application/x-www-form-urlencoded` body with the same encoding as
/// [`query`]: Stripe's request bodies are form-encoded parameters
/// (<https://docs.stripe.com/api#intro>).
pub(crate) fn form_body(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", percent_encode(key), percent_encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// `text` percent-encoded per RFC 3986 (unreserved characters kept), for a
/// value placed in one path segment (a Search Console site URL, a LinkedIn
/// URN): `/`, `:`, `?` and `#` are all encoded, so the value cannot add a
/// segment, a query or a fragment.
pub(crate) fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A bearer credential read from the environment variable the connector's
/// manifest injects it as. The value never appears in `Debug` output or in an
/// error.
#[derive(Clone)]
pub struct BearerCredential {
    var: &'static str,
    token: Option<String>,
}

impl BearerCredential {
    /// The credential the process environment holds in `var` (an empty value
    /// counts as none).
    pub fn from_env(var: &'static str) -> Self {
        let token = std::env::var(var).ok().filter(|token| !token.trim().is_empty());
        Self { var, token }
    }

    /// A credential with an explicit value (`None`: absent), for in-process
    /// drivers and tests.
    pub fn new(var: &'static str, token: Option<String>) -> Self {
        Self { var, token }
    }

    /// The environment variable it is read from.
    pub fn var(&self) -> &'static str {
        self.var
    }

    /// Whether a value is present.
    pub fn is_present(&self) -> bool {
        self.token.is_some()
    }

    /// The token, or the tool error a call without one is.
    pub(crate) fn token(&self) -> Result<&str, ToolError> {
        self.token.as_deref().ok_or_else(|| {
            ToolError::failed(format!(
                "{} is not set: the connector's credential was not injected into this session \
                 (seal it with `ah credentials add` and enable the connector)",
                self.var
            ))
        })
    }
}

impl fmt::Debug for BearerCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BearerCredential")
            .field("var", &self.var)
            .field("present", &self.token.is_some())
            .finish()
    }
}

/// A request for `path` under the client's base with the bearer credential and
/// `Accept: application/json`.
pub(crate) fn authorized(
    http: &SaasHttpClient,
    method: Method,
    path: &str,
    credential: &BearerCredential,
) -> Result<RequestBuilder, ToolError> {
    let token = credential.token()?;
    let request = http.request(method, path).map_err(|error| match error {
        // Every path is built from checked ids, so this is a defect, but it
        // must still not send anything.
        HttpError::InvalidPath { .. } => ToolError::InvalidArguments(error.to_string()),
        other => ToolError::failed(other.to_string()),
    })?;
    Ok(request.bearer_auth(token).header(reqwest::header::ACCEPT, "application/json"))
}

/// Send `request` and return the JSON body of a `2xx` answer.
///
/// Anything else is a tool error the model can read: the transport failure,
/// or the provider's status and its JSON error body under `details` (a `3xx`
/// included: redirects are not followed, § The connector server).
pub(crate) async fn send(
    http: &SaasHttpClient,
    provider: &str,
    request: RequestBuilder,
) -> Result<Value, ToolError> {
    let response = http.send_json(request).await.map_err(|error| ToolError::Failed {
        message: format!("the {provider} API request failed: {error}"),
        details: None,
    })?;
    match response.status {
        200..=299 => Ok(response.body),
        status => Err(ToolError::Failed {
            message: format!(
                "the {provider} API answered HTTP {status}{}",
                match status {
                    300..=399 => " (a redirect, which the connector does not follow)",
                    401 => " (the credential was refused)",
                    403 => " (the credential lacks a permission this call needs)",
                    404 => " (no such object)",
                    429 => " (rate limited; retry later)",
                    _ => "",
                }
            ),
            details: Some(json!({"status": status, "body": response.body})),
        }),
    }
}

/// The tool error a `tools/call` of a write tool is when it is not an
/// approved execution ([`crate::approved`]): the server lists write tools so
/// the gateway can hold them, and runs one only for the approved-call
/// executor's call.
pub(crate) fn write_tool_not_executed_here(tool: &str) -> ToolError {
    ToolError::Failed {
        message: format!(
            "{tool} is write-gated: it runs only as the execution of an approved proposal, never \
             as a direct call to the connector server. Call it through the Connector Tool \
             Gateway, which holds it as an approval proposal."
        ),
        details: Some(json!({"tool": tool, "executed": false})),
    }
}

/// A list tool's result: `records` of `kind`, and how to fetch the next page.
pub(crate) fn list_output(
    connector: &str,
    kind: &str,
    records: Vec<Value>,
    page: Value,
) -> ToolOutput {
    ToolOutput::new(json!({
        "connector": connector,
        "kind": kind,
        "count": records.len(),
        "records": records,
        "page": page,
    }))
}

/// The array under `key` of a provider list body (an absent or non-array
/// value is an empty list).
pub(crate) fn array<'a>(body: &'a Value, key: &str) -> &'a [Value] {
    body.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// The string at `pointer` (RFC 6901), if it is one.
pub(crate) fn text(value: &Value, pointer: &str) -> Value {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .map_or(Value::Null, |s| Value::String(s.to_string()))
}

/// A JSON REST API reached with a bearer credential: the client of the
/// marketing and CRM connectors (M5), whose providers all take and answer
/// JSON. `headers` are fixed request headers every call carries (LinkedIn's
/// API version), compile-time constants like the base itself.
#[derive(Clone, Debug)]
pub struct JsonApi {
    provider: &'static str,
    http: SaasHttpClient,
    credential: BearerCredential,
    headers: &'static [(&'static str, &'static str)],
}

impl JsonApi {
    /// The API of `provider` (named in tool errors) over `http` (bound to the
    /// connector's compile-time base in production) with `credential`.
    pub fn new(provider: &'static str, http: SaasHttpClient, credential: BearerCredential) -> Self {
        Self {
            provider,
            http,
            credential,
            headers: &[],
        }
    }

    /// The same API with fixed `headers` on every request.
    pub fn with_headers(mut self, headers: &'static [(&'static str, &'static str)]) -> Self {
        self.headers = headers;
        self
    }

    /// The provider name.
    pub fn provider(&self) -> &'static str {
        self.provider
    }

    fn request(&self, method: Method, path: &str) -> Result<RequestBuilder, ToolError> {
        let mut request = authorized(&self.http, method, path, &self.credential)?;
        for (name, value) in self.headers {
            request = request.header(*name, *value);
        }
        Ok(request)
    }

    /// `GET path`; the JSON body of a `2xx` answer.
    pub(crate) async fn get(&self, path: &str) -> Result<Value, ToolError> {
        let request = self.request(Method::GET, path)?;
        send(&self.http, self.provider, request).await
    }

    /// `method path` with a JSON `body`; the JSON body of a `2xx` answer
    /// (`null` for an empty one, such as a `204`).
    pub(crate) async fn send_json(
        &self,
        method: Method,
        path: &str,
        body: &Value,
    ) -> Result<Value, ToolError> {
        let request = self
            .request(method, path)?
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string());
        send(&self.http, self.provider, request).await
    }
}

/// The result of a write function: the provider's object as a normalised
/// `record`, the provider's raw answer, and the idempotency key the call ran
/// under. `provider_deduplicates` says whether the provider itself refuses a
/// second request with the same key; for the marketing and CRM providers it
/// never does (none of their APIs takes an idempotency key), so a lost answer
/// of a write that is not naturally idempotent is ambiguous to its executor
/// (§ Marketing and CRM connector handlers).
pub(crate) fn write_output(
    connector: &str,
    kind: &str,
    record: Value,
    raw: Value,
    idempotency_key: &str,
    provider_deduplicates: bool,
) -> ToolOutput {
    ToolOutput::new(json!({
        "connector": connector,
        "kind": kind,
        "record": record,
        "raw": raw,
        "idempotency": {"key": idempotency_key, "provider_deduplicates": provider_deduplicates},
    }))
}

/// Whether `email` is a plain ASCII `local@domain` address with a dotted
/// domain: enough to refuse a value that is not an address before it is sent
/// (the provider validates it fully).
pub(crate) fn is_plain_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    let local_ok = !local.is_empty()
        && local.len() <= 64
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~.".contains(&b));
    let domain_ok = domain.len() <= 253
        && domain.contains('.')
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        });
    local_ok && domain_ok
}

/// An RFC 3339 instant argument (`2026-11-15T09:30:00Z`), normalised to UTC
/// with whole seconds.
pub(crate) fn rfc3339_utc(key: &str, text: &str) -> Result<String, ToolError> {
    chrono::DateTime::parse_from_rfc3339(text)
        .map(|instant| instant.with_timezone(&chrono::Utc).format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .map_err(|_| {
            invalid(format!(
                "`{key}` must be an RFC 3339 instant (2026-11-15T09:30:00Z)"
            ))
        })
}

/// The schema of an RFC 3339 instant argument.
pub(crate) fn instant_schema(description: &str) -> Value {
    json!({"type": "string", "format": "date-time", "description": description})
}

/// The schema of a free-text argument of at most `max` characters.
pub(crate) fn text_schema(max: usize, description: &str) -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": max, "description": description})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usd_amounts_are_exact_cents_or_refused() {
        for (value, cents) in [
            (json!(150), 15_000),
            (json!(150.5), 15_050),
            (json!(150.25), 15_025),
            (json!(150.0), 15_000),
            (json!("0.01"), 1),
            (json!(" 99.9 "), 9_990),
        ] {
            assert_eq!(usd_to_cents(&value), Ok(cents), "{value}");
        }
        for bad in [
            json!(0),
            json!(-5),
            json!("-5"),
            json!(1.005),
            json!(1e21),
            json!("1e3"),
            json!("12,50"),
            json!(".5"),
            json!(""),
            json!(true),
            json!(null),
            json!(1_000_000_001),
        ] {
            assert!(usd_to_cents(&bad).is_err(), "{bad} must be refused");
        }
        assert_eq!(cents_to_decimal(15_025), "150.25");
        assert_eq!(cents_to_decimal(-5), "-0.05");
        assert_eq!(cents_to_json_number(15_025), json!(150.25));
        assert_eq!(cents_to_json_number(MAX_USD_CENTS), json!(1_000_000_000.0));
    }

    #[test]
    fn ids_keys_and_queries_cannot_change_the_request_shape() {
        assert!(is_object_id("ch_3MmlLrLkdIwHu7ix0snN0B15"));
        assert!(is_object_id("8a7f6c2e-1d2b-4b9a-9a55-2f1f8f3c9d10"));
        for bad in ["", "a/b", "a?b", "a#b", "..", "a b", "a%2Fb", "é"] {
            assert!(!is_object_id(bad), "{bad:?}");
        }
        assert!(check_idempotency_key("prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B").is_ok());
        for bad in ["", "a b", &"x".repeat(51), "a/b"] {
            assert!(check_idempotency_key(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            query(&[
                ("query", "select * from Account".into()),
                ("minorversion", "75".into())
            ]),
            "?query=select%20%2A%20from%20Account&minorversion=75"
        );
        assert_eq!(
            query(&[("created[gte]", "1".into())]),
            "?created%5Bgte%5D=1"
        );
        assert_eq!(query(&[]), "");
        assert_eq!(
            form_body(&[("evidence[receipt]".into(), "a&b=c".into())]),
            "evidence%5Breceipt%5D=a%26b%3Dc"
        );
    }

    #[test]
    fn arguments_are_checked_strictly() {
        let map = json!({"limit": 5, "date": "2026-10-31", "flag": true, "id": "x_1"});
        let map = map.as_object().unwrap();
        assert!(
            Args::new(map, &["limit"]).is_err(),
            "an unknown key is refused"
        );
        let args = Args::new(map, &["limit", "date", "flag", "id"]).unwrap();
        assert_eq!(args.limit("limit", 10, 100).unwrap(), 5);
        assert!(args.limit("limit", 10, 4).is_err());
        assert_eq!(
            args.opt_date("date").unwrap().unwrap().to_string(),
            "2026-10-31"
        );
        assert_eq!(args.opt_bool("flag").unwrap(), Some(true));
        assert_eq!(args.req_id("id").unwrap(), "x_1");
        assert!(args.req_str("missing").is_err());
        for bad in ["2026-1-31", "20260-10-31", "2026-02-30", "2026/10/31"] {
            let map = json!({"date": bad});
            let args = Args::new(map.as_object().unwrap(), &["date"]).unwrap();
            assert!(args.opt_date("date").is_err(), "{bad}");
        }
    }

    #[test]
    fn emails_and_instants_are_checked() {
        assert!(is_plain_email("ops@example.com"));
        assert!(is_plain_email("first.last+tag@mail.example.co"));
        for bad in [
            "",
            "a",
            "a@b",
            "@example.com",
            "a@-x.com",
            "a b@example.com",
            "a@exa mple.com",
            "é@example.com",
        ] {
            assert!(!is_plain_email(bad), "{bad:?}");
        }
        assert_eq!(
            rfc3339_utc("at", "2026-11-15T11:30:00+02:00").unwrap(),
            "2026-11-15T09:30:00Z"
        );
        assert!(rfc3339_utc("at", "2026-11-15").is_err());
        assert_eq!(
            percent_encode("sc-domain:example.com"),
            "sc-domain%3Aexample.com"
        );
        assert_eq!(
            percent_encode("https://example.com/"),
            "https%3A%2F%2Fexample.com%2F"
        );
    }

    #[test]
    fn a_credential_never_prints_its_value() {
        let credential = BearerCredential::new("STRIPE_API_KEY", Some("rk_live_secret".into()));
        assert!(!format!("{credential:?}").contains("rk_live_secret"));
        let absent = BearerCredential::new("STRIPE_API_KEY", None);
        let error = absent.token().unwrap_err().to_string();
        assert!(error.contains("STRIPE_API_KEY is not set"), "{error}");
    }
}
