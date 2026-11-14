// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The mandatory telemetry secret scrubber.
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md` § "Outbound Secret
//! Shielding Guarantee". An observability endpoint is a third-party egress
//! channel, so every span passes through [`scrub_telemetry_attributes`]
//! before it is queued — [`crate::TelemetryEmitter::emit`] is the only way
//! into the export queue, and it always calls it. The scrubber:
//!
//! 1. drops content attributes and events (prompt/completion text, tool-call
//!    arguments, command argv and output) that the [`ContentPolicy`] does not
//!    opt into — export is metadata-only by default;
//! 2. **fails closed**: when the session's shield could not be initialized
//!    ([`TelemetryShield::Failed`]), drops *all* content and stamps
//!    `ah.secret_shield.content_suppressed = true` on spans of a session that
//!    asked for content;
//! 3. scans every remaining string (span name, attribute values, event
//!    attributes, status message) with the session's [`SecretScanner`]s —
//!    known secret values and pattern detectors supplied by the component
//!    that owns them — and always with the built-in URL credential stripper
//!    (`https://user:token@host` -> `https://[REDACTED]@host`);
//! 4. stamps `ah.secret_shield.redactions_applied = <count>` when anything
//!    was replaced.

use std::fmt;
use std::sync::Arc;

use ah_config_types::telemetry::OtelConfig;
use aho_corasick::{AhoCorasick, MatchKind};

use crate::span::{Attribute, AttributeValue, SpanRecord};

/// The replacement for a secret that has no session placeholder.
pub const REDACTED: &str = "[REDACTED]";
/// Span attribute: number of secret occurrences the scrubber replaced.
pub const ATTR_REDACTIONS_APPLIED: &str = "ah.secret_shield.redactions_applied";
/// Span attribute: content was suppressed because the shield failed.
pub const ATTR_CONTENT_SUPPRESSED: &str = "ah.secret_shield.content_suppressed";

/// A source of secret detections the scrubber applies to every string.
///
/// Implemented by the component that owns the secrets: `llm-api-proxy`
/// supplies its session's known values (mapped to their session placeholders)
/// and the shared pattern detectors; [`KnownValueScanner`] covers callers
/// that only hold a list of values.
pub trait SecretScanner: Send + Sync + fmt::Debug {
    /// Replace every secret in `text`. `None` when nothing matched, else the
    /// scrubbed text and the number of replacements.
    fn scrub(&self, text: &str) -> Option<(String, usize)>;
}

/// Why a scanner could not be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("telemetry secret shield failed to initialize: {0}")]
pub struct ShieldInitError(pub String);

/// Exact-match scanner over known secret values (Aho-Corasick,
/// leftmost-longest so a secret contained in a longer one never splits the
/// longer one's replacement).
pub struct KnownValueScanner {
    automaton: Option<AhoCorasick>,
    replacements: Vec<String>,
}

impl fmt::Debug for KnownValueScanner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never print the patterns: they are the secrets.
        f.debug_struct("KnownValueScanner")
            .field("patterns", &self.replacements.len())
            .finish()
    }
}

impl KnownValueScanner {
    /// Build from `(secret, replacement)` pairs; empty secrets are skipped.
    pub fn new(pairs: impl IntoIterator<Item = (String, String)>) -> Result<Self, ShieldInitError> {
        let (values, replacements): (Vec<String>, Vec<String>) =
            pairs.into_iter().filter(|(value, _)| !value.is_empty()).unzip();
        let automaton = if values.is_empty() {
            None
        } else {
            Some(
                AhoCorasick::builder()
                    .match_kind(MatchKind::LeftmostLongest)
                    .build(&values)
                    .map_err(|error| ShieldInitError(error.to_string()))?,
            )
        };
        Ok(Self {
            automaton,
            replacements,
        })
    }
}

impl SecretScanner for KnownValueScanner {
    fn scrub(&self, text: &str) -> Option<(String, usize)> {
        let automaton = self.automaton.as_ref()?;
        let mut out = String::new();
        let mut last = 0;
        let mut count = 0;
        for m in automaton.find_iter(text) {
            out.push_str(&text[last..m.start()]);
            out.push_str(&self.replacements[m.pattern().as_usize()]);
            last = m.end();
            count += 1;
        }
        if count == 0 {
            return None;
        }
        out.push_str(&text[last..]);
        Some((out, count))
    }
}

/// Replace the user-info of every `scheme://user:secret@host` URL in `text`
/// with [`REDACTED`] (RFC 3986 § 3.2.1 calls user-info credentials
/// deprecated precisely because they leak). The authority ends at `/`, `?`,
/// `#`, whitespace or a quote.
pub fn strip_url_credentials(text: &str) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut last = 0;
    let mut count = 0;
    let mut search = 0;
    while let Some(found) = text[search..].find("://") {
        let authority_start = search + found + 3;
        let authority_len = text[authority_start..]
            .find(|c: char| {
                matches!(c, '/' | '?' | '#' | '"' | '\'' | '<' | '>' | '`') || c.is_whitespace()
            })
            .unwrap_or(text.len() - authority_start);
        let authority = &text[authority_start..authority_start + authority_len];
        if let Some(at) = authority.rfind('@') {
            if at > 0 && authority[..at] != *REDACTED {
                out.push_str(&text[last..authority_start]);
                out.push_str(REDACTED);
                last = authority_start + at;
                count += 1;
            }
        }
        search = authority_start + authority_len;
    }
    if count == 0 {
        return None;
    }
    out.push_str(&text[last..]);
    Some((out, count))
}

/// One session's telemetry shield.
#[derive(Clone, Debug)]
pub enum TelemetryShield {
    /// The shield initialized; these scanners run on every string (in
    /// order), followed by the URL credential stripper.
    Ready(Vec<Arc<dyn SecretScanner>>),
    /// The shield could not be initialized. Content is suppressed
    /// (fail-closed); metadata is still exported, URL-stripped.
    Failed(String),
}

impl TelemetryShield {
    /// A shield with the given scanners.
    pub fn ready(scanners: Vec<Arc<dyn SecretScanner>>) -> Self {
        Self::Ready(scanners)
    }

    /// A shield for a component that holds no session secrets: only the
    /// built-in URL credential stripper runs.
    pub fn without_session_secrets() -> Self {
        Self::Ready(Vec::new())
    }

    /// A failed shield (fail-closed).
    pub fn failed(reason: impl Into<String>) -> Self {
        Self::Failed(reason.into())
    }

    /// The shield for a scanner build result.
    pub fn from_result(result: Result<Vec<Arc<dyn SecretScanner>>, ShieldInitError>) -> Self {
        match result {
            Ok(scanners) => Self::Ready(scanners),
            Err(error) => Self::Failed(error.0),
        }
    }

    /// Whether the shield initialized.
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }

    /// Scrub one string. Returns the replacement text (when changed) and the
    /// number of redactions.
    pub fn scrub_text(&self, text: &str) -> (Option<String>, usize) {
        let mut current: Option<String> = None;
        let mut count = 0;
        if let Self::Ready(scanners) = self {
            for scanner in scanners {
                let input = current.as_deref().unwrap_or(text);
                if let Some((scrubbed, n)) = scanner.scrub(input) {
                    current = Some(scrubbed);
                    count += n;
                }
            }
        }
        let input = current.as_deref().unwrap_or(text);
        if let Some((scrubbed, n)) = strip_url_credentials(input) {
            current = Some(scrubbed);
            count += n;
        }
        (current, count)
    }
}

/// Which content a session exports (all `false` by default).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ContentPolicy {
    /// Prompt and completion text (`include_prompts`).
    pub include_prompts: bool,
    /// Tool-call argument bodies (`include_tool_arguments`).
    pub include_tool_arguments: bool,
    /// Command argv (`include_command_args`).
    pub include_command_args: bool,
    /// Command stdout/stderr (`include_command_output`).
    pub include_command_output: bool,
}

impl ContentPolicy {
    /// The policy a `[telemetry.otel]` table selects.
    pub fn from_config(config: &OtelConfig) -> Self {
        Self {
            include_prompts: config.include_prompts,
            include_tool_arguments: config.include_tool_arguments,
            include_command_args: config.include_command_args,
            include_command_output: config.include_command_output,
        }
    }

    /// Whether any content is requested.
    pub fn any(&self) -> bool {
        self.include_prompts
            || self.include_tool_arguments
            || self.include_command_args
            || self.include_command_output
    }

    /// Whether content of `kind` is requested.
    pub fn allows(&self, kind: ContentKind) -> bool {
        match kind {
            ContentKind::Prompt => self.include_prompts,
            ContentKind::ToolArguments => self.include_tool_arguments,
            ContentKind::CommandArgs => self.include_command_args,
            ContentKind::CommandOutput => self.include_command_output,
        }
    }
}

/// The content classes of the spec's export controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentKind {
    /// Prompt or completion text.
    Prompt,
    /// Tool-call arguments or results.
    ToolArguments,
    /// Command argv / command line.
    CommandArgs,
    /// Command stdout/stderr.
    CommandOutput,
}

/// Content event name: a request prompt (captured after request shielding).
pub const EVENT_CONTENT_PROMPT: &str = "gen_ai.content.prompt";
/// Content event name: a completion (captured before response rehydration).
pub const EVENT_CONTENT_COMPLETION: &str = "gen_ai.content.completion";
/// Attribute carrying prompt text on [`EVENT_CONTENT_PROMPT`].
pub const ATTR_PROMPT: &str = "gen_ai.prompt";
/// Attribute carrying completion text on [`EVENT_CONTENT_COMPLETION`].
pub const ATTR_COMPLETION: &str = "gen_ai.completion";
/// Attribute carrying a command's argv.
pub const ATTR_COMMAND_ARGS: &str = "process.command_args";

/// The content class of attribute `key`, `None` for metadata.
pub fn content_kind_of_attribute(key: &str) -> Option<ContentKind> {
    match key {
        ATTR_PROMPT
        | ATTR_COMPLETION
        | EVENT_CONTENT_PROMPT
        | EVENT_CONTENT_COMPLETION
        | "gen_ai.input.messages"
        | "gen_ai.output.messages"
        | crate::vendor::LANGFUSE_OBSERVATION_INPUT
        | crate::vendor::LANGFUSE_OBSERVATION_OUTPUT
        | "gen_ai.system_instructions" => Some(ContentKind::Prompt),
        "gen_ai.tool.call.arguments" | "gen_ai.tool.call.result" => {
            Some(ContentKind::ToolArguments)
        }
        ATTR_COMMAND_ARGS | "process.command_line" | "ah.command.args" => {
            Some(ContentKind::CommandArgs)
        }
        "ah.command.output" | "ah.command.stdout" | "ah.command.stderr" => {
            Some(ContentKind::CommandOutput)
        }
        _ => None,
    }
}

/// The content class of event `name`, `None` for a metadata event.
pub fn content_kind_of_event(name: &str) -> Option<ContentKind> {
    match name {
        EVENT_CONTENT_PROMPT | EVENT_CONTENT_COMPLETION => Some(ContentKind::Prompt),
        _ => None,
    }
}

/// What [`scrub_telemetry_attributes`] did to one span.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScrubReport {
    /// Secret occurrences replaced.
    pub redactions: usize,
    /// Content attributes and events removed (policy or fail-closed).
    pub content_removed: usize,
    /// Whether the fail-closed suppression applied.
    pub content_suppressed: bool,
}

/// Scrub `span` in place: apply the content policy, the fail-closed
/// invariant and the secret scanners, and stamp the shield attributes. See
/// the module documentation for the exact order.
pub fn scrub_telemetry_attributes(
    span: &mut SpanRecord,
    shield: &TelemetryShield,
    policy: &ContentPolicy,
) -> ScrubReport {
    let mut report = ScrubReport::default();
    let shield_failed = !shield.is_ready();
    let keep = |kind: Option<ContentKind>| match kind {
        None => true,
        Some(kind) => !shield_failed && policy.allows(kind),
    };

    let before = span.attributes.len() + span.events.len();
    span.attributes.retain(|attr| keep(content_kind_of_attribute(&attr.key)));
    span.events.retain(|event| keep(content_kind_of_event(&event.name)));
    let mut removed = before - (span.attributes.len() + span.events.len());
    for event in &mut span.events {
        let len = event.attributes.len();
        event.attributes.retain(|attr| keep(content_kind_of_attribute(&attr.key)));
        removed += len - event.attributes.len();
    }
    report.content_removed = removed;

    let mut scrub = |text: &mut String| {
        let (scrubbed, n) = shield.scrub_text(text);
        if let Some(scrubbed) = scrubbed {
            *text = scrubbed;
        }
        report.redactions += n;
    };
    scrub(&mut span.name);
    let scrub_attrs = |attrs: &mut Vec<Attribute>, scrub: &mut dyn FnMut(&mut String)| {
        for attr in attrs {
            match &mut attr.value {
                AttributeValue::String(text) => scrub(text),
                AttributeValue::StringArray(items) => items.iter_mut().for_each(&mut *scrub),
                _ => {}
            }
        }
    };
    scrub_attrs(&mut span.attributes, &mut scrub);
    for event in &mut span.events {
        scrub(&mut event.name);
        scrub_attrs(&mut event.attributes, &mut scrub);
    }
    if let crate::span::SpanStatus::Error(message) = &mut span.status {
        scrub(message);
    }

    if shield_failed && policy.any() {
        report.content_suppressed = true;
        span.set_attribute(ATTR_CONTENT_SUPPRESSED, true);
    }
    if report.redactions > 0 {
        span.set_attribute(ATTR_REDACTIONS_APPLIED, report.redactions as i64);
    }
    report
}

/// Scrub the attributes of one metric measurement in place, before it is
/// aggregated: metrics never carry content, so every content attribute is
/// removed whatever the policy, and every remaining string runs through the
/// shield's scanners and the URL credential stripper exactly as span
/// strings do. Returns the number of redactions.
///
/// Metric attributes are metadata, which the fail-closed rule still exports
/// (URL-stripped) when the session's shield failed; no
/// `ah.secret_shield.*` flag is stamped, because a flag would split the
/// metric's series.
pub fn scrub_metric_attributes(attributes: &mut Vec<Attribute>, shield: &TelemetryShield) -> usize {
    attributes.retain(|attr| content_kind_of_attribute(&attr.key).is_none());
    let mut redactions = 0;
    let mut scrub = |text: &mut String| {
        let (scrubbed, n) = shield.scrub_text(text);
        if let Some(scrubbed) = scrubbed {
            *text = scrubbed;
        }
        redactions += n;
    };
    for attr in attributes.iter_mut() {
        match &mut attr.value {
            AttributeValue::String(text) => scrub(text),
            AttributeValue::StringArray(items) => items.iter_mut().for_each(&mut scrub),
            _ => {}
        }
    }
    redactions
}

#[cfg(test)]
mod tests {
    //! No mocks: the scrubber runs on real span records.
    use super::*;
    use crate::span::{Attribute, SpanKind};

    const SECRET: &str = "ghp_0123456789abcdefABCDEF0123456789abcd";

    fn known() -> TelemetryShield {
        let scanner =
            KnownValueScanner::new([(SECRET.to_string(), "[AH_TKN_0123456789ab]".into())]).unwrap();
        TelemetryShield::ready(vec![Arc::new(scanner)])
    }

    fn span_with_content() -> SpanRecord {
        let mut span = SpanRecord::root("cargo test", SpanKind::Internal);
        span.set_attribute("gen_ai.request.model", "claude-x");
        span.set_attribute("gen_ai.usage.input_tokens", 42_i64);
        span.set_attribute(ATTR_COMMAND_ARGS, vec![format!("GITHUB_TOKEN={SECRET}")]);
        span.set_attribute(
            "url.full",
            "https://bot:hunter2hunter2@git.example/repo.git",
        );
        span.add_event(
            EVENT_CONTENT_PROMPT,
            vec![Attribute::new(ATTR_PROMPT, format!("use {SECRET}"))],
        );
        span.set_error(format!("push failed with {SECRET}"));
        span
    }

    #[test]
    fn scrubs_known_values_and_url_credentials_and_counts_them() {
        let mut span = span_with_content();
        let policy = ContentPolicy {
            include_prompts: true,
            include_command_args: true,
            ..Default::default()
        };
        let report = scrub_telemetry_attributes(&mut span, &known(), &policy);
        let rendered = format!("{span:?}");
        assert!(!rendered.contains(SECRET), "{rendered}");
        assert!(!rendered.contains("hunter2"), "{rendered}");
        assert!(rendered.contains("[AH_TKN_0123456789ab]"));
        assert!(rendered.contains("https://[REDACTED]@git.example/repo.git"));
        assert_eq!(report.redactions, 4);
        assert_eq!(
            span.attribute(ATTR_REDACTIONS_APPLIED),
            Some(&AttributeValue::I64(4))
        );
        // Metadata passes through unaltered.
        assert_eq!(
            span.attribute("gen_ai.usage.input_tokens"),
            Some(&AttributeValue::I64(42))
        );
        assert!(span.attribute(ATTR_CONTENT_SUPPRESSED).is_none());
    }

    #[test]
    fn metadata_only_by_default() {
        let mut span = span_with_content();
        let report = scrub_telemetry_attributes(&mut span, &known(), &ContentPolicy::default());
        assert!(span.attribute(ATTR_COMMAND_ARGS).is_none());
        assert!(span.events.is_empty());
        assert_eq!(report.content_removed, 2);
        assert!(!report.content_suppressed);
        assert_eq!(
            span.attribute("gen_ai.request.model"),
            Some(&"claude-x".into())
        );
    }

    #[test]
    fn failed_shield_suppresses_content_and_flags_the_span() {
        let mut span = span_with_content();
        let policy = ContentPolicy {
            include_prompts: true,
            include_command_args: true,
            ..Default::default()
        };
        let report =
            scrub_telemetry_attributes(&mut span, &TelemetryShield::failed("boom"), &policy);
        assert!(report.content_suppressed);
        assert!(span.attribute(ATTR_COMMAND_ARGS).is_none());
        assert!(span.events.is_empty());
        assert_eq!(
            span.attribute(ATTR_CONTENT_SUPPRESSED),
            Some(&AttributeValue::Bool(true))
        );
        // The URL stripper is built in and still runs.
        assert!(!format!("{span:?}").contains("hunter2"));
    }

    #[test]
    fn url_stripping_edge_cases() {
        assert_eq!(strip_url_credentials("no urls here"), None);
        assert_eq!(strip_url_credentials("http://host/a@b"), None);
        assert_eq!(
            strip_url_credentials("a postgres://u:p@db:5432/x and \"https://t@h\"").unwrap(),
            (
                "a postgres://[REDACTED]@db:5432/x and \"https://[REDACTED]@h\"".into(),
                2
            )
        );
        assert_eq!(strip_url_credentials("https://[REDACTED]@h"), None);
    }
}
