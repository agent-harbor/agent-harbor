// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Feedback requests announced on the tray.
//!
//! The tray is a channel (specs/Communication-Channels.md, "Tray Channel"):
//! a feedback request from a task that arrived on it is delivered back to
//! it. A native menu line can only carry a short label and a link, so every
//! request is an *announcement*: the question, what it needs that the tray
//! cannot show, and a link to the Agent Harbor app that serves it in full.
//! A request about a mockup derived from the user's own product carries the
//! mockup's disclaimer, and the tray shows it in full with the request.
//!
//! Ported from `electron-app/src/main/tray-activity.ts`. The daemon lists
//! deliveries at `GET /api/v1/feedback-deliveries?channel=tray`.

use std::collections::{BTreeSet, HashMap};

use ah_rest_api_contract::{
    ChannelCapability, FeedbackDeliveryFeed, FeedbackDeliveryState, MockupDisclaimer,
};
use anyhow::{Context, bail};

/// The tray's channel identifier.
pub const TRAY_CHANNEL: &str = "tray";
/// Longest question text in a menu row before it is ellipsized.
pub const FEEDBACK_MENU_QUESTION_CHARS: usize = 60;
/// Marks the menu row of a request about a derived mockup.
pub const MOCKUP_ROW_PREFIX: &str = "[Mockup]";
const DISCLAIMER_ROW_INDENT: &str = "    ";

/// The disclaimer split the way surfaces lay it out: that this is a mockup,
/// and that differences are mockup artifacts.
pub const MOCKUP_HALF: &str = "This is a visual mockup, not a rendering of your actual product.";
pub const DIFFERENCES_HALF: &str =
    "Differences from your real screens are artifacts of the mockup, not proposed changes.";

/// What the tray shows for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackEntry {
    pub feedback_id: String,
    pub question: String,
    /// The surface that serves the request in full.
    pub link: String,
    /// Plain-language names of what the request needs that the tray lacks.
    pub missing: Vec<String>,
    /// False once the request was withdrawn.
    pub live: bool,
    /// The request shows a mockup derived from the user's own product.
    pub derived_mockup: bool,
}

/// Requests that appeared and requests that went away between two feeds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FeedbackChange {
    pub announced: Vec<FeedbackEntry>,
    pub retracted: Vec<FeedbackEntry>,
}

/// One row of the tray menu's feedback section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackMenuRow {
    pub label: String,
    pub enabled: bool,
    /// Opened when the row is selected; absent for headings and disclaimer
    /// lines.
    pub link: Option<String>,
}

/// An OS notification announcing a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackNotification {
    pub title: String,
    pub body: String,
}

fn capability_phrase(capability: ChannelCapability) -> &'static str {
    match capability {
        ChannelCapability::RichContent => "formatted content",
        ChannelCapability::Attachments => "attached images or pages",
        ChannelCapability::Annotation => "drawing on the design",
        ChannelCapability::InteractiveHtml => "an interactive page",
        ChannelCapability::VariantComparison => "comparing variants side by side",
        ChannelCapability::InlineReply => "answering in place",
    }
}

/// Parse the tray's feed into what the tray shows.
///
/// Strict on everything the tray acts on: a feed for another channel, a
/// delivery without an http(s) link, or a derived marker without its exact
/// disclaimer is an error rather than something rendered, because an
/// announcement the tray cannot link from, or a mockup shown without its
/// disclaimer, is the silent degradation the channel model forbids.
pub fn parse_tray_feedback_feed(json: &str) -> anyhow::Result<Vec<FeedbackEntry>> {
    let feed: FeedbackDeliveryFeed =
        serde_json::from_str(json).context("tray feedback feed is malformed")?;
    if feed.channel != TRAY_CHANNEL {
        bail!("tray feedback feed is for channel {:?}", feed.channel);
    }
    feed.items
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let delivery = item.delivery;
            if delivery.channel != TRAY_CHANNEL {
                bail!("items[{index}].delivery.channel is {:?}", delivery.channel);
            }
            let scheme = delivery.link.split_once("://").map(|(scheme, _)| scheme);
            if !matches!(scheme, Some("http" | "https")) {
                bail!(
                    "items[{index}].delivery.link must be http(s): {:?}",
                    delivery.link
                );
            }
            if item.feedback_id.is_empty() || item.question.is_empty() {
                bail!("items[{index}] lacks its id or question");
            }
            // Every live delivery is an announcement on the tray: it cannot
            // take an answer in place, so answering in place is always
            // missing, alongside whatever else the request needs.
            let mut unmet = delivery.unmet.iter().copied().collect::<BTreeSet<_>>();
            unmet.insert(ChannelCapability::InlineReply);
            let mut missing = delivery
                .needs
                .iter()
                .copied()
                .filter(|need| unmet.contains(need))
                .collect::<Vec<_>>();
            missing.extend(unmet.iter().copied().filter(|need| !delivery.needs.contains(need)));
            let mut seen = BTreeSet::new();
            missing.retain(|need| seen.insert(*need));
            Ok(FeedbackEntry {
                feedback_id: item.feedback_id,
                question: item.question,
                link: delivery.link,
                missing: missing.into_iter().map(capability_phrase).map(str::to_owned).collect(),
                live: delivery.state != FeedbackDeliveryState::Retracted,
                derived_mockup: item.derived.is_some(),
            })
        })
        .collect()
}

/// What changed between two successive feeds. A request that vanishes
/// without a retraction (answered elsewhere, expired) also counts as
/// retracted.
pub fn diff_feedback(previous: &[FeedbackEntry], next: &[FeedbackEntry]) -> FeedbackChange {
    let before = previous
        .iter()
        .map(|entry| (entry.feedback_id.as_str(), entry))
        .collect::<HashMap<_, _>>();
    let after = next
        .iter()
        .map(|entry| (entry.feedback_id.as_str(), entry))
        .collect::<HashMap<_, _>>();
    let announced = next
        .iter()
        .filter(|entry| {
            entry.live && !before.get(entry.feedback_id.as_str()).is_some_and(|old| old.live)
        })
        .cloned()
        .collect();
    let retracted = previous
        .iter()
        .filter(|entry| entry.live)
        .filter_map(|entry| match after.get(entry.feedback_id.as_str()) {
            None => Some(FeedbackEntry {
                live: false,
                ..entry.clone()
            }),
            Some(now) if !now.live => Some((*now).clone()),
            Some(_) => None,
        })
        .collect();
    FeedbackChange {
        announced,
        retracted,
    }
}

fn ellipsize(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut cut = flat.chars().take(max - 1).collect::<String>();
    cut.push('…');
    cut
}

/// The feedback section of the tray menu: a heading and one row per live
/// request, each opening the Agent Harbor app at the request. A request
/// about a derived mockup carries both halves of its disclaimer, in full,
/// directly under it.
pub fn feedback_menu_section(entries: &[FeedbackEntry]) -> Vec<FeedbackMenuRow> {
    let live = entries.iter().filter(|entry| entry.live).collect::<Vec<_>>();
    if live.is_empty() {
        return Vec::new();
    }
    let mut rows = vec![FeedbackMenuRow {
        label: if live.len() == 1 {
            "Needs your input — 1 request".to_owned()
        } else {
            format!("Needs your input — {} requests", live.len())
        },
        enabled: false,
        link: None,
    }];
    for entry in live {
        let question = ellipsize(&entry.question, FEEDBACK_MENU_QUESTION_CHARS);
        let needs = if entry.missing.is_empty() {
            String::new()
        } else {
            format!(" (needs {})", entry.missing.join(", "))
        };
        let prefix = if entry.derived_mockup {
            format!("{MOCKUP_ROW_PREFIX} ")
        } else {
            String::new()
        };
        rows.push(FeedbackMenuRow {
            label: format!("{prefix}{question}{needs} — Open in Agent Harbor"),
            enabled: true,
            link: Some(entry.link.clone()),
        });
        if entry.derived_mockup {
            for half in [MOCKUP_HALF, DIFFERENCES_HALF] {
                rows.push(FeedbackMenuRow {
                    label: format!("{DISCLAIMER_ROW_INDENT}{half}"),
                    enabled: false,
                    link: None,
                });
            }
        }
    }
    rows
}

/// The notification announcing a request: its question, the mockup
/// disclaimer in full when there is one, what it needs, and where to open it.
pub fn feedback_notification(entry: &FeedbackEntry, where_to_open: &str) -> FeedbackNotification {
    let mut body = entry.question.clone();
    if entry.derived_mockup {
        body.push('\n');
        body.push_str(MockupDisclaimer.text());
    }
    if !entry.missing.is_empty() {
        body.push_str(&format!(" It needs {}.", entry.missing.join(", ")));
    }
    if !where_to_open.is_empty() {
        body.push(' ');
        body.push_str(where_to_open);
    }
    FeedbackNotification {
        title: "Agent Harbor needs your input".to_owned(),
        body,
    }
}

/// The `agent-harbor://` deep link that opens a feedback request in the app.
///
/// Delivery links name the WebUI route `/tasks/<task>?feedback=<id>` on the
/// daemon's origin (specs/Communication-Channels.md "Tray Channel"); the app
/// serves the same route from `agent-harbor://task/<task>?feedback=<id>`
/// (specs/Handling-AH-URL-Scheme.md). `None` for any other link, which then
/// opens in the browser.
pub fn app_deep_link(link: &str) -> Option<String> {
    let rest = link.strip_prefix("https://").or_else(|| link.strip_prefix("http://"))?;
    let (_origin, path_and_query) = rest.split_once('/')?;
    let path_and_query = path_and_query.split('#').next().unwrap_or_default();
    let (path, query) = path_and_query.split_once('?')?;
    let task_id = path.strip_prefix("tasks/")?.trim_end_matches('/');
    let task_id_ok = (6..=128).contains(&task_id.len())
        && task_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !task_id_ok {
        return None;
    }
    let feedback_id = query.split('&').find_map(|pair| pair.strip_prefix("feedback="))?;
    let feedback_id_ok = (1..=128).contains(&feedback_id.len())
        && feedback_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'));
    feedback_id_ok.then(|| format!("agent-harbor://task/{task_id}?feedback={feedback_id}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn feedback_links_become_app_deep_links() {
        assert_eq!(
            app_deep_link("http://127.0.0.1:3001/tasks/task_01J9?feedback=fb-1").as_deref(),
            Some("agent-harbor://task/task_01J9?feedback=fb-1")
        );
        assert_eq!(
            app_deep_link("https://ah.example/tasks/abc123/?x=1&feedback=f.2#top").as_deref(),
            Some("agent-harbor://task/abc123?feedback=f.2")
        );
        for other in [
            "http://127.0.0.1:3001/tasks/abc123",
            "http://127.0.0.1:3001/sessions/abc123?feedback=fb-1",
            "http://127.0.0.1:3001/tasks/abc?feedback=fb-1",
            "http://127.0.0.1:3001/tasks/abc123?feedback=a%2Fb",
            "http://127.0.0.1:3001/tasks/abc123?feedback=",
            "file:///tasks/abc123?feedback=fb-1",
        ] {
            assert_eq!(app_deep_link(other), None, "{other}");
        }
    }
    use super::*;

    fn feed(items: &str) -> String {
        format!(r#"{{"channel":"tray","items":[{items}]}}"#)
    }

    fn item(id: &str, state: &str, extra: &str) -> String {
        format!(
            r#"{{"feedbackId":"{id}","taskId":"t1","type":"question","question":"Which layout should the launcher use?",
                "status":"pending","delivery":{{"channel":"tray","mode":"announcement","needs":["rich_content","inline_reply"],
                "unmet":["rich_content"],"link":"http://127.0.0.1:3001/tasks/t1?feedback={id}","state":"{state}",
                "deliveredAt":"2026-10-12T00:00:00Z"}}{extra}}}"#
        )
    }

    #[test]
    fn halves_are_the_contract_disclaimer() {
        assert_eq!(
            format!("{MOCKUP_HALF} {DIFFERENCES_HALF}"),
            MockupDisclaimer.text()
        );
    }

    #[test]
    fn parses_announcements_with_what_they_need() {
        let entries = parse_tray_feedback_feed(&feed(&item("f1", "delivered", ""))).expect("feed");
        assert_eq!(entries.len(), 1);
        assert!(entries[0].live);
        assert_eq!(
            entries[0].missing,
            vec!["formatted content", "answering in place"]
        );
        assert!(!entries[0].derived_mockup);
    }

    #[test]
    fn refuses_other_channels_bad_links_and_bare_derived_markers() {
        let other = feed(&item("f1", "delivered", "")).replacen(
            r#""channel":"tray""#,
            r#""channel":"launcher""#,
            1,
        );
        assert!(parse_tray_feedback_feed(&other).is_err());
        let ftp = feed(&item("f1", "delivered", "")).replace("http://127.0.0.1", "ftp://127.0.0.1");
        assert!(parse_tray_feedback_feed(&ftp).is_err());
        let bare = feed(&item(
            "f1",
            "delivered",
            r#","derived":{"disclaimer":"just a mockup"}"#,
        ));
        assert!(parse_tray_feedback_feed(&bare).is_err());
    }

    #[test]
    fn derived_mockups_carry_their_disclaimer_in_the_menu_and_notification() {
        let derived = format!(
            r#","derived":{{"disclaimer":"{}"}}"#,
            MockupDisclaimer.text()
        );
        let entries =
            parse_tray_feedback_feed(&feed(&item("f1", "delivered", &derived))).expect("feed");
        assert!(entries[0].derived_mockup);
        let rows = feedback_menu_section(&entries);
        assert_eq!(rows[0].label, "Needs your input — 1 request");
        assert!(rows[1].label.starts_with("[Mockup] Which layout"));
        assert!(rows[1].label.ends_with("— Open in Agent Harbor"));
        assert_eq!(
            rows[1].link.as_deref(),
            Some("http://127.0.0.1:3001/tasks/t1?feedback=f1")
        );
        assert_eq!(rows[2].label.trim(), MOCKUP_HALF);
        assert_eq!(rows[3].label.trim(), DIFFERENCES_HALF);

        let notification = feedback_notification(&entries[0], "Open it from the tray.");
        assert!(notification.body.contains(MockupDisclaimer.text()));
        assert!(notification.body.ends_with("Open it from the tray."));
    }

    #[test]
    fn diff_reports_new_and_withdrawn_requests() {
        let first = parse_tray_feedback_feed(&feed(&item("f1", "delivered", ""))).expect("feed");
        let both = parse_tray_feedback_feed(&feed(&format!(
            "{},{}",
            item("f1", "delivered", ""),
            item("f2", "delivered", "")
        )))
        .expect("feed");
        let change = diff_feedback(&first, &both);
        assert_eq!(change.announced.len(), 1);
        assert_eq!(change.announced[0].feedback_id, "f2");
        assert!(change.retracted.is_empty());

        let withdrawn =
            parse_tray_feedback_feed(&feed(&item("f2", "retracted", ""))).expect("feed");
        let change = diff_feedback(&both, &withdrawn);
        assert!(change.announced.is_empty());
        assert_eq!(
            change
                .retracted
                .iter()
                .map(|entry| entry.feedback_id.as_str())
                .collect::<Vec<_>>(),
            vec!["f1", "f2"]
        );
        assert!(feedback_menu_section(&withdrawn).is_empty());
    }

    #[test]
    fn long_questions_are_ellipsized_in_the_menu() {
        let long = "word ".repeat(30);
        assert_eq!(
            ellipsize(&long, FEEDBACK_MENU_QUESTION_CHARS).chars().count(),
            60
        );
        assert!(ellipsize(&long, FEEDBACK_MENU_QUESTION_CHARS).ends_with('…'));
    }
}
