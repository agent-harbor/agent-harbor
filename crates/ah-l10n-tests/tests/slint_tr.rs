// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Slint half of the build helper (specs/Localization.md § Slint
//! launcher, L10N-AREQ5): the `@tr()` scanner assigns contexts as the Slint
//! compiler does, and the text-level pseudo transform reproduces the shared
//! vectors, so a generated catalog and a Fluent message agree.

use ah_l10n::pseudo::{Part, Pseudo, transform_parts};
use ah_l10n::slint_tr::{TrString, pseudo_po, pseudo_text, scan};

#[test]
fn ah_l10n_slint_tr_scan() {
    let source = r#"
import { Theme } from "common.slint";
export global Strings {
    out property <string> hint: @tr("Hint");
}
component Chip inherits Rectangle {
    label: @tr("Remove {}", root.text);
}
export component Main inherits Window {
    title: "Agent Harbor";
    Text { text: @tr("menu" => "Open"); }
    Text { text: @tr("{n} file" | "{n} files" % count); }
    Text { text: root.chat ? @tr("Send \"now\"") : @tr("Wait"); }
}
"#;
    let found = scan(source).expect("scans");
    let tr = |context: &str, text: &str, plural: Option<&str>| TrString {
        context: context.into(),
        text: text.into(),
        plural: plural.map(Into::into),
    };
    assert_eq!(
        found,
        vec![
            tr("Strings", "Hint", None),
            tr("Chip", "Remove {}", None),
            tr("menu", "Open", None),
            tr("Main", "{n} file", Some("{n} files")),
            tr("Main", "Send \"now\"", None),
            tr("Main", "Wait", None),
        ]
    );
    assert!(scan("x: @tr(unquoted);").is_err());

    let po = pseudo_po(Pseudo::EnXA, &found);
    assert!(
        po.contains("msgctxt \"Chip\"\nmsgid \"Remove {}\"\nmsgstr \"["),
        "{po}"
    );
    assert!(po.contains("msgid_plural \"{n} files\""), "{po}");
    assert!(po.contains("msgid \"Send \\\"now\\\"\""), "{po}");
}

/// The text-level transform reproduces every shared vector, as the Fluent
/// path does in ah_l10n_pseudo_vectors.
#[test]
fn ah_l10n_transform_parts_matches_the_vectors() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../l10n/pseudo-vectors.toml"
    );
    let vectors: toml::Value = toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let list = vectors.get("vector").and_then(|v| v.as_array()).expect("vectors");
    assert!(list.len() >= 5);
    for vector in list {
        let source = vector.get("source").and_then(|s| s.as_str()).unwrap();
        let args = vector.get("args").and_then(|a| a.as_table()).cloned().unwrap_or_default();
        let mut parts = Vec::new();
        let mut rest = source;
        while let Some(start) = rest.find("{$") {
            if start > 0 {
                parts.push(Part::Text(&rest[..start]));
            }
            let end = rest[start..].find('}').unwrap() + start;
            let name = &rest[start + 2..end];
            parts.push(Part::Placeholder(args[name].as_str().unwrap()));
            rest = &rest[end + 1..];
        }
        if !rest.is_empty() {
            parts.push(Part::Text(rest));
        }
        for (pseudo, field) in [(Pseudo::EnXA, "en-XA"), (Pseudo::ArXB, "ar-XB")] {
            let expected = vector.get(field).and_then(|s| s.as_str()).unwrap();
            assert_eq!(
                transform_parts(pseudo, &parts),
                expected,
                "{field} of {source:?}"
            );
        }
    }
    // Slint placeholders stay as they are; `{{` is a literal brace.
    assert_eq!(pseudo_text(Pseudo::ArXB, "{}"), "{}");
    assert_eq!(
        pseudo_text(Pseudo::ArXB, "Remove {}"),
        "\u{202E}Remove \u{202C}\u{2068}{}\u{2069}"
    );
}
