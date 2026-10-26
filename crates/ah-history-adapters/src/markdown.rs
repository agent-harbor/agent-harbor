// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rich text to Markdown: the transcripts agents read are CommonMark,
//! whatever the platform wrote.
//!
//! - [`slack_to_markdown`] converts Slack's `mrkdwn`
//!   (<https://api.slack.com/reference/surfaces/formatting>): `*bold*`,
//!   `_italic_`, `~strike~`, `<url|label>` links, `<@U…>` user and `<#C…>`
//!   channel mentions (resolved to names), `<!here>`-style special mentions,
//!   and the three escaped entities `&amp;`, `&lt;`, `&gt;`. Code spans and
//!   blocks are kept verbatim.
//! - [`html_to_markdown`] converts an e-mail's HTML body: paragraphs, line
//!   breaks, headings, emphasis, links (`http`, `https` and `mailto` only:
//!   a `javascript:` or `data:` link keeps its text and loses its target),
//!   lists, block quotes, preformatted text and code. Scripts, styles,
//!   comments and the document head are dropped, entities are decoded
//!   (HTML's named references for the common characters, and every numeric
//!   reference), and whitespace is collapsed as a browser would.
//!
//! Neither converter interprets anything: the output is text for an agent to
//! read, never markup a browser renders.

/// Convert Slack `mrkdwn` to Markdown. `user_name` resolves a user id
/// (`U0123`) and `channel_name` a channel id to a display name.
pub fn slack_to_markdown(
    text: &str,
    user_name: &dyn Fn(&str) -> Option<String>,
    channel_name: &dyn Fn(&str) -> Option<String>,
) -> String {
    let mut out = String::with_capacity(text.len());
    for (segment, is_code) in split_code(text) {
        if is_code {
            out.push_str(&decode_slack_entities(segment));
            continue;
        }
        let linked = slack_angle_tokens(segment, user_name, channel_name);
        let mut converted = convert_emphasis(&linked, '*', "**");
        converted = convert_emphasis(&converted, '_', "*");
        converted = convert_emphasis(&converted, '~', "~~");
        out.push_str(&converted);
    }
    out
}

/// Split `text` into `(segment, is_code)`: triple-backtick blocks and
/// single-backtick spans are code.
fn split_code(text: &str) -> Vec<(&str, bool)> {
    let mut parts = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let fence = rest.find("```");
        let tick = rest.find('`');
        match (fence, tick) {
            (Some(start), _) if tick == Some(start) => {
                let after = &rest[start + 3..];
                match after.find("```") {
                    Some(end) => {
                        parts.push((&rest[..start], false));
                        parts.push((&rest[start..start + 3 + end + 3], true));
                        rest = &rest[start + 3 + end + 3..];
                    }
                    None => {
                        parts.push((rest, false));
                        break;
                    }
                }
            }
            (_, Some(start)) => {
                let after = &rest[start + 1..];
                match after.find('`') {
                    Some(end) => {
                        parts.push((&rest[..start], false));
                        parts.push((&rest[start..start + 1 + end + 1], true));
                        rest = &rest[start + 1 + end + 1..];
                    }
                    None => {
                        parts.push((rest, false));
                        break;
                    }
                }
            }
            _ => {
                parts.push((rest, false));
                break;
            }
        }
    }
    parts
}

fn decode_slack_entities(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// Replace Slack's `<…>` tokens (links, mentions) and decode its entities.
fn slack_angle_tokens(
    text: &str,
    user_name: &dyn Fn(&str) -> Option<String>,
    channel_name: &dyn Fn(&str) -> Option<String>,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        out.push_str(&decode_slack_entities(&rest[..open]));
        let after = &rest[open + 1..];
        let Some(close) = after.find('>') else {
            out.push_str(&decode_slack_entities(&rest[open..]));
            return out;
        };
        let token = &after[..close];
        let (target, label) = match token.split_once('|') {
            Some((target, label)) => (target, Some(decode_slack_entities(label))),
            None => (token, None),
        };
        let rendered = if let Some(user) = target.strip_prefix('@') {
            let name = user_name(user).or(label).unwrap_or_else(|| user.to_string());
            format!("@{}", name.trim_start_matches('@'))
        } else if let Some(channel) = target.strip_prefix('#') {
            let name = channel_name(channel).or(label).unwrap_or_else(|| channel.to_string());
            format!("#{}", name.trim_start_matches('#'))
        } else if let Some(special) = target.strip_prefix('!') {
            match label {
                Some(label) => label,
                None => {
                    let word = special.split('^').next().unwrap_or(special);
                    format!("@{word}")
                }
            }
        } else {
            let url = decode_slack_entities(target);
            match label {
                Some(label) if label != url => format!("[{label}]({url})"),
                _ if url.starts_with("mailto:") => url.trim_start_matches("mailto:").to_string(),
                _ => format!("<{url}>"),
            }
        };
        out.push_str(&rendered);
        rest = &after[close + 1..];
    }
    out.push_str(&decode_slack_entities(rest));
    out
}

/// Replace `marker…marker` emphasis by `open…open`, where the opening marker
/// starts a word and the closing one ends one (Slack's rule), so `2*3*4` or a
/// `snake_case_name` are left alone.
fn convert_emphasis(text: &str, marker: char, replacement: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let boundary = |c: Option<&char>| c.is_none_or(|c| !c.is_alphanumeric());
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == marker
            && boundary(i.checked_sub(1).and_then(|p| chars.get(p)))
            && chars.get(i + 1).is_some_and(|c| !c.is_whitespace() && *c != marker)
        {
            // Find the closing marker on the same line.
            let mut j = i + 1;
            let mut found = None;
            while j < chars.len() && chars[j] != '\n' {
                if chars[j] == marker && !chars[j - 1].is_whitespace() && boundary(chars.get(j + 1))
                {
                    found = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(end) = found {
                out.push_str(replacement);
                out.extend(&chars[i + 1..end]);
                out.push_str(replacement);
                i = end + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Convert an HTML document or fragment to Markdown (see the module
/// documentation).
pub fn html_to_markdown(html: &str) -> String {
    let mut converter = HtmlConverter::default();
    converter.run(html);
    tidy(&converter.finish())
}

#[derive(Default)]
struct HtmlConverter {
    /// Output buffers: the document, then one per open link or quote.
    stack: Vec<Frame>,
    pre: usize,
    lists: Vec<Option<u32>>,
}

enum Frame {
    Root(String),
    Link { href: Option<String>, text: String },
    Quote(String),
}

impl Frame {
    fn buffer(&mut self) -> &mut String {
        match self {
            Self::Root(text) | Self::Quote(text) | Self::Link { text, .. } => text,
        }
    }
}

impl HtmlConverter {
    fn out(&mut self) -> &mut String {
        if self.stack.is_empty() {
            self.stack.push(Frame::Root(String::new()));
        }
        self.stack.last_mut().expect("a frame").buffer()
    }

    fn push_text(&mut self, text: &str) {
        let decoded = decode_html_entities(text);
        if self.pre > 0 {
            self.out().push_str(&decoded);
            return;
        }
        let mut collapsed = String::with_capacity(decoded.len());
        let mut space = false;
        for c in decoded.chars() {
            if c.is_whitespace() && c != '\u{a0}' {
                space = true;
            } else {
                if space {
                    collapsed.push(' ');
                }
                space = false;
                collapsed.push(if c == '\u{a0}' { ' ' } else { c });
            }
        }
        if space {
            collapsed.push(' ');
        }
        let out = self.out();
        if out.is_empty() || out.ends_with('\n') || out.ends_with(' ') {
            out.push_str(collapsed.trim_start());
        } else {
            out.push_str(&collapsed);
        }
    }

    fn block_break(&mut self) {
        let out = self.out();
        let trimmed_len = out.trim_end_matches(' ').len();
        out.truncate(trimmed_len);
        if !out.is_empty() && !out.ends_with("\n\n") {
            if out.ends_with('\n') {
                out.push('\n');
            } else {
                out.push_str("\n\n");
            }
        }
    }

    fn run(&mut self, html: &str) {
        let mut rest = html;
        while let Some(open) = rest.find('<') {
            self.push_text(&rest[..open]);
            let after = &rest[open..];
            if let Some(comment) = after.strip_prefix("<!--") {
                rest = comment.find("-->").map_or("", |end| &comment[end + 3..]);
                continue;
            }
            let Some(close) = after.find('>') else {
                self.push_text(after);
                return;
            };
            let tag = &after[1..close];
            rest = &after[close + 1..];
            let closing = tag.starts_with('/');
            let body = tag.trim_start_matches('/').trim_end_matches('/');
            let name: String = body
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase();
            if !closing && matches!(name.as_str(), "script" | "style" | "head" | "title") {
                // Skip to the matching close tag.
                let lower = rest.to_ascii_lowercase();
                let end = format!("</{name}");
                rest = match lower.find(&end) {
                    Some(at) => rest[at..].find('>').map_or("", |gt| &rest[at + gt + 1..]),
                    None => "",
                };
                continue;
            }
            self.tag(&name, body, closing);
        }
        self.push_text(rest);
    }

    fn tag(&mut self, name: &str, body: &str, closing: bool) {
        match (name, closing) {
            ("br", _) => {
                let out = self.out();
                let len = out.trim_end_matches(' ').len();
                out.truncate(len);
                out.push('\n');
            }
            ("p" | "div" | "section" | "article" | "table" | "tr" | "header" | "footer", _) => {
                self.block_break()
            }
            ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", false) => {
                self.block_break();
                let level = name[1..].parse::<usize>().unwrap_or(1);
                let prefix = format!("{} ", "#".repeat(level));
                self.out().push_str(&prefix);
            }
            ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", true) => self.block_break(),
            ("strong" | "b", _) => self.out().push_str("**"),
            ("em" | "i", _) => self.out().push('*'),
            ("s" | "strike" | "del", _) => self.out().push_str("~~"),
            ("code", _) if self.pre == 0 => self.out().push('`'),
            ("pre", false) => {
                self.block_break();
                self.out().push_str("```\n");
                self.pre += 1;
            }
            ("pre", true) => {
                self.pre = self.pre.saturating_sub(1);
                let out = self.out();
                if !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str("```");
                self.block_break();
            }
            ("hr", _) => {
                self.block_break();
                self.out().push_str("---");
                self.block_break();
            }
            ("ul", false) => {
                self.block_break();
                self.lists.push(None);
            }
            ("ol", false) => {
                self.block_break();
                self.lists.push(Some(0));
            }
            ("ul" | "ol", true) => {
                self.lists.pop();
                self.block_break();
            }
            ("li", false) => {
                let depth = self.lists.len().saturating_sub(1);
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{n}. ")
                    }
                    _ => "- ".to_string(),
                };
                let out = self.out();
                let len = out.trim_end_matches(' ').len();
                out.truncate(len);
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(&"  ".repeat(depth));
                out.push_str(&marker);
            }
            ("td" | "th", false) => {
                let out = self.out();
                if !out.is_empty() && !out.ends_with('\n') && !out.ends_with(' ') {
                    out.push(' ');
                }
            }
            ("img", _) => {
                if let Some(alt) = attribute(body, "alt").filter(|alt| !alt.trim().is_empty()) {
                    self.push_text(&format!("[image: {}]", alt.trim()));
                }
            }
            ("a", false) => {
                let href = attribute(body, "href")
                    .map(|href| decode_html_entities(href.trim()))
                    .filter(|href| {
                        let lower = href.to_ascii_lowercase();
                        lower.starts_with("http://")
                            || lower.starts_with("https://")
                            || lower.starts_with("mailto:")
                    });
                self.stack.push(Frame::Link {
                    href,
                    text: String::new(),
                });
            }
            ("a", true) => {
                if let Some(Frame::Link { .. }) = self.stack.last() {
                    if let Some(Frame::Link { href, text }) = self.stack.pop() {
                        let text = text.trim().to_string();
                        let rendered = match href {
                            Some(href) if text.is_empty() => format!("<{href}>"),
                            Some(href) if text == href || format!("mailto:{text}") == href => text,
                            Some(href) => format!("[{text}]({href})"),
                            None => text,
                        };
                        self.out().push_str(&rendered);
                    }
                }
            }
            ("blockquote", false) => {
                self.block_break();
                self.stack.push(Frame::Quote(String::new()));
            }
            ("blockquote", true) => {
                if let Some(Frame::Quote(_)) = self.stack.last() {
                    if let Some(Frame::Quote(text)) = self.stack.pop() {
                        let quoted: Vec<String> = tidy(&text)
                            .lines()
                            .map(|line| {
                                if line.is_empty() {
                                    ">".to_string()
                                } else {
                                    format!("> {line}")
                                }
                            })
                            .collect();
                        self.block_break();
                        self.out().push_str(&quoted.join("\n"));
                        self.block_break();
                    }
                }
            }
            _ => {}
        }
    }

    fn finish(mut self) -> String {
        // Unclosed links and quotes keep their text.
        let mut text = String::new();
        while let Some(frame) = self.stack.pop() {
            let inner = match frame {
                Frame::Root(t) | Frame::Quote(t) | Frame::Link { text: t, .. } => t,
            };
            text = format!("{inner}{text}");
        }
        text
    }
}

/// One attribute's value from a tag body (`a href="…"`).
fn attribute<'a>(body: &'a str, name: &str) -> Option<&'a str> {
    let lower = body.to_ascii_lowercase();
    let mut search = 0;
    while let Some(found) = lower[search..].find(name) {
        let at = search + found;
        let before_ok = at == 0 || lower.as_bytes()[at - 1].is_ascii_whitespace();
        let rest = lower[at + name.len()..].trim_start();
        if before_ok && rest.starts_with('=') {
            let offset = body.len() - rest.len() + 1;
            let value = body[offset..].trim_start();
            return Some(match value.chars().next() {
                Some(q @ ('"' | '\'')) => {
                    let inner = &value[1..];
                    &inner[..inner.find(q).unwrap_or(inner.len())]
                }
                _ => {
                    let end = value.find(char::is_whitespace).unwrap_or(value.len());
                    &value[..end]
                }
            });
        }
        search = at + name.len();
    }
    None
}

/// Decode HTML character references: the common named ones and every
/// numeric one (<https://html.spec.whatwg.org/multipage/named-characters.html>).
pub fn decode_html_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let end = after.find(';').filter(|end| *end <= 10);
        let Some(end) = end else {
            out.push('&');
            rest = after;
            continue;
        };
        let name = &after[..end];
        let decoded = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            "ndash" => Some('–'),
            "mdash" => Some('—'),
            "hellip" => Some('…'),
            "lsquo" => Some('‘'),
            "rsquo" => Some('’'),
            "ldquo" => Some('“'),
            "rdquo" => Some('”'),
            "copy" => Some('©'),
            "reg" => Some('®'),
            "trade" => Some('™'),
            "euro" => Some('€'),
            "bull" => Some('•'),
            "eacute" => Some('é'),
            "egrave" => Some('è'),
            "aacute" => Some('á'),
            "agrave" => Some('à'),
            "iacute" => Some('í'),
            "oacute" => Some('ó'),
            "uacute" => Some('ú'),
            "auml" => Some('ä'),
            "ouml" => Some('ö'),
            "uuml" => Some('ü'),
            "szlig" => Some('ß'),
            "ccedil" => Some('ç'),
            "ntilde" => Some('ñ'),
            _ => name.strip_prefix('#').and_then(|number| {
                let value = match number.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => number.parse::<u32>().ok(),
                }?;
                char::from_u32(value).filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
            }),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &after[end + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Trim each line's trailing spaces and collapse runs of blank lines.
fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank = 0;
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(id: &str) -> Option<String> {
        match id {
            "U0ADA" => Some("Fixture Ada".to_string()),
            "C0GEN" => Some("general".to_string()),
            _ => None,
        }
    }

    /// Slack's mrkdwn: emphasis, links, mentions, entities; code verbatim;
    /// emphasis markers inside words left alone.
    #[test]
    fn slack_mrkdwn_becomes_markdown() {
        let converted = slack_to_markdown(
            "*Deploy* is _done_ ~not~ for <@U0ADA> in <#C0GEN> &amp; <#C0XYZ|ops>; see \
             <https://ci.example/run/7|run 7> or <https://ci.example/x>. <!here> \
             `keep *this* _raw_` and 2*3*4 snake_case_name &lt;tag&gt;\n```\n*not bold*\n```",
            &names,
            &names,
        );
        assert_eq!(
            converted,
            "**Deploy** is *done* ~~not~~ for @Fixture Ada in #general & #ops; see \
             [run 7](https://ci.example/run/7) or <https://ci.example/x>. @here \
             `keep *this* _raw_` and 2*3*4 snake_case_name <tag>\n```\n*not bold*\n```"
        );
        assert_eq!(
            slack_to_markdown(
                "<@U0UNKNOWN|fallback> <mailto:a@example.invalid|a@example.invalid>",
                &names,
                &names
            ),
            "@fallback [a@example.invalid](mailto:a@example.invalid)"
        );
    }

    /// An e-mail's HTML: structure kept, scripts and styles dropped, unsafe
    /// links lose their target, entities decoded, whitespace collapsed.
    #[test]
    fn html_becomes_markdown() {
        let html = "<html><head><title>x</title><style>p{color:red}</style></head><body>\
            <h2>Quarterly   plan</h2><p>Hello <b>team</b>,<br>the <i>draft</i> is \
            <a href=\"https://docs.example/plan\">here</a> and \
            <a href=\"javascript:alert(1)\">not here</a>.</p>\
            <ul><li>first</li><li>second &amp; third</li></ul>\
            <ol><li>one</li><li>two</li></ol>\
            <blockquote><p>quoted line</p></blockquote>\
            <pre>let x = 1;\n  indented</pre><script>steal()</script>\
            <p>caf&eacute; &#233; &#x263A; &nbsp;end<img alt=\"chart\" src=\"cid:1\"></p>\
            <!-- hidden --></body></html>";
        assert_eq!(
            html_to_markdown(html),
            "## Quarterly plan\n\nHello **team**,\nthe *draft* is [here](https://docs.example/plan) \
             and not here.\n\n- first\n- second & third\n\n1. one\n2. two\n\n> quoted line\n\n\
             ```\nlet x = 1;\n  indented\n```\n\ncafé é ☺  end[image: chart]"
        );
        assert_eq!(html_to_markdown("plain <unclosed"), "plain <unclosed");
    }
}
