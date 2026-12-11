// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS9: the Markdown converters (`ah_history_adapters::markdown`) seen from
//! outside the crate, for documented behaviour the converters' own unit
//! tests leave open: code kept verbatim whatever precedes it, every named
//! character reference decoded, table cells kept apart, runs of blank lines
//! collapsed, and a link's target taken from its own `href` attribute.
//!
//! No mock: the converters are pure functions over invented text.

use ah_history_adapters::markdown::{decode_html_entities, html_to_markdown, slack_to_markdown};

fn slack(text: &str) -> String {
    slack_to_markdown(text, &|_| None, &|_| None)
}

/// Slack code is kept verbatim (`specs/Sensitive-Data-Sources.md` §
/// "Extraction quality"): a fenced block stays one block after an inline
/// code span, even when the block itself holds a lone backtick, so the
/// emphasis markers inside it are not converted.
#[test]
fn a_code_block_after_a_code_span_stays_verbatim() {
    let text = "`cfg` then ```\nlet s = `x;\n*keep* _this_\n```";
    assert_eq!(slack(text), text);
    // Outside the code the same markers are converted.
    assert_eq!(
        slack("`cfg` then *bold* ```\nlet s = `x;\n*keep*\n```"),
        "`cfg` then **bold** ```\nlet s = `x;\n*keep*\n```"
    );
}

/// Each named character reference the converter knows decodes to the
/// character the HTML standard assigns it
/// (<https://html.spec.whatwg.org/multipage/named-characters.html>), in a
/// bare string as in an e-mail body; a name it does not know stays as
/// written.
#[test]
fn every_named_reference_decodes_to_its_character() {
    const NAMED: &[(&str, char)] = &[
        ("amp", '&'),
        ("lt", '<'),
        ("gt", '>'),
        ("quot", '"'),
        ("apos", '\''),
        ("nbsp", '\u{a0}'),
        ("ndash", '\u{2013}'),
        ("mdash", '\u{2014}'),
        ("hellip", '\u{2026}'),
        ("lsquo", '\u{2018}'),
        ("rsquo", '\u{2019}'),
        ("ldquo", '\u{201c}'),
        ("rdquo", '\u{201d}'),
        ("copy", '\u{a9}'),
        ("reg", '\u{ae}'),
        ("trade", '\u{2122}'),
        ("euro", '\u{20ac}'),
        ("bull", '\u{2022}'),
        ("eacute", '\u{e9}'),
        ("egrave", '\u{e8}'),
        ("aacute", '\u{e1}'),
        ("agrave", '\u{e0}'),
        ("iacute", '\u{ed}'),
        ("oacute", '\u{f3}'),
        ("uacute", '\u{fa}'),
        ("auml", '\u{e4}'),
        ("ouml", '\u{f6}'),
        ("uuml", '\u{fc}'),
        ("szlig", '\u{df}'),
        ("ccedil", '\u{e7}'),
        ("ntilde", '\u{f1}'),
    ];
    for (name, character) in NAMED {
        assert_eq!(
            decode_html_entities(&format!("heron&{name};kestrel")),
            format!("heron{character}kestrel"),
            "&{name};"
        );
    }
    assert_eq!(
        html_to_markdown("<p>it&apos;s 5&euro; in der Stra&szlig;e</p>"),
        "it's 5\u{20ac} in der Stra\u{df}e"
    );
    assert_eq!(decode_html_entities("&bogus; &amp"), "&bogus; &amp");
}

/// A table's cells stay separate words (a search for one cell's text must
/// not find it fused with its neighbour's), each row its own paragraph.
#[test]
fn table_cells_stay_apart() {
    assert_eq!(
        html_to_markdown(
            "<table><tr><th>Bird</th><th>Count</th></tr>\
             <tr><td>heron</td><td>3</td></tr></table>"
        ),
        "Bird Count\n\nheron 3"
    );
}

/// The converted text is tidied: a run of blank lines collapses to one, so
/// a message padded with line breaks does not become pages of empty lines.
#[test]
fn a_run_of_line_breaks_leaves_one_blank_line() {
    assert_eq!(
        html_to_markdown("heron<br><br><br><br>kestrel"),
        "heron\n\nkestrel"
    );
    assert_eq!(html_to_markdown("heron<br>kestrel"), "heron\nkestrel");
}

/// A link's target is its own `href` attribute: neither an attribute whose
/// name merely ends in `href` nor one whose value mentions it, in any case
/// and with spaces around the `=`.
#[test]
fn a_link_s_target_is_its_own_href() {
    for html in [
        r#"<a xhref="https://decoy.example/" href="https://docs.example/plan">plan</a>"#,
        r#"<a title="href=https://decoy.example/" href="https://docs.example/plan">plan</a>"#,
        r#"<a data-href='https://decoy.example/' HREF = "https://docs.example/plan">plan</a>"#,
    ] {
        assert_eq!(
            html_to_markdown(html),
            "[plan](https://docs.example/plan)",
            "{html}"
        );
    }
}
