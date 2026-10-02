// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Independent adversarial review of the Active Proxy M2a assembler.
//!
//! These cases were written by the M2a reviewer, separately from the author's
//! `logical_item_assembly.rs`, to attack the three invariants the assembler
//! promises under arbitrary fragmentation:
//!
//! 1. the emitted frames always re-concatenate to the exact input bytes;
//! 2. no partial item is ever emitted as `ItemCompleted`;
//! 3. a consumer driving a `ReleaseGate` releases frames in stream order and
//!    never releases a frame that carries an unresolved item.
//!
//! The SSE variants follow the WHATWG event-stream interpretation
//! (<https://html.spec.whatwg.org/multipage/server-sent-events.html#event-stream-interpretation>):
//! CRLF, LF, and lone CR terminators, one leading UTF-8 BOM, comments,
//! `event:`/`id:`/`retry:` fields, multi-line `data:` joined by LF, and empty
//! event blocks. Provider shapes follow the OpenAI Chat Completions and
//! Responses streaming references, the Anthropic Messages streaming
//! reference, and the Gemini `GenerateContentResponse` reference linked from
//! `src/item.rs`.

use std::collections::{BTreeSet, HashSet};
use std::error::Error;
use std::fs::File;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use ah_active_proxy::{
    AssemblyEvent, AssemblyLimits, FrameKind, FrameRecord, ItemAssembler, ItemFailure,
    ItemFailureKind, ItemRef, ItemSelection, LimitKind, LimitViolation, LogicalItem, ReleaseGate,
    Transport, WireFormat,
};

type TestResult = Result<(), Box<dyn Error>>;

// ------------------------------------------------------------------ logging

/// Run `test` with a unique, create-only log under
/// `target/test-logs/ah-active-proxy/`; on failure the panic names the log
/// path and size (AGENTS.md "Test writing guidelines").
fn run_logged(test_name: &str, test: impl FnOnce(&mut File) -> TestResult) {
    let directory =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-active-proxy");
    std::fs::create_dir_all(&directory).expect("create test log directory");
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let path = directory.join(format!("{test_name}-{}-{stamp}.log", std::process::id()));
    let mut log = File::options()
        .write(true)
        .create_new(true)
        .open(&path)
        .expect("create unique test log");
    let outcome = catch_unwind(AssertUnwindSafe(|| test(&mut log)));
    let message = match outcome {
        Ok(Ok(())) => return,
        Ok(Err(error)) => error.to_string(),
        Err(payload) => payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "test panicked".to_owned()),
    };
    let _ = writeln!(log, "FAILED: {message}");
    let _ = log.flush();
    let size = std::fs::metadata(&path).map_or(0, |m| m.len());
    panic!("{message}\nfull log: {} ({size} bytes)", path.display());
}

// ----------------------------------------------------------------- fixtures

struct Sse {
    name: &'static str,
    format: WireFormat,
    /// LF-delimited fixture text.
    text: &'static str,
}

const SSE_FIXTURES: &[Sse] = &[
    Sse {
        name: "openai_chat_tools.sse",
        format: WireFormat::OpenAiChatCompletions,
        text: include_str!("fixtures/openai_chat_tools.sse"),
    },
    Sse {
        name: "openai_chat_interleaved.sse",
        format: WireFormat::OpenAiChatCompletions,
        text: include_str!("fixtures/openai_chat_interleaved.sse"),
    },
    Sse {
        name: "openai_responses_tools.sse",
        format: WireFormat::OpenAiResponses,
        text: include_str!("fixtures/openai_responses_tools.sse"),
    },
    Sse {
        name: "openai_responses_interleaved.sse",
        format: WireFormat::OpenAiResponses,
        text: include_str!("fixtures/openai_responses_interleaved.sse"),
    },
    Sse {
        name: "anthropic_messages_tools.sse",
        format: WireFormat::AnthropicMessages,
        text: include_str!("fixtures/anthropic_messages_tools.sse"),
    },
    Sse {
        name: "anthropic_messages_max_tokens.sse",
        format: WireFormat::AnthropicMessages,
        text: include_str!("fixtures/anthropic_messages_max_tokens.sse"),
    },
    Sse {
        name: "gemini_generate_content_tools.sse",
        format: WireFormat::GeminiGenerateContent,
        text: include_str!("fixtures/gemini_generate_content_tools.sse"),
    },
];

fn sse_fixture(name: &str) -> &'static Sse {
    SSE_FIXTURES
        .iter()
        .find(|f| f.name == name)
        .unwrap_or_else(|| panic!("unknown fixture {name}"))
}

/// Event blocks of an LF fixture, each as its field lines (no terminators).
fn blocks(text: &str) -> Vec<Vec<&str>> {
    text.split("\n\n")
        .filter(|block| !block.trim().is_empty())
        .map(|block| block.lines().collect())
        .collect()
}

// ------------------------------------------------------------------ driving

fn run(
    format: WireFormat,
    selection: ItemSelection,
    limits: AssemblyLimits,
    input: &[u8],
    cuts: &[usize],
    now: Instant,
) -> Vec<AssemblyEvent> {
    let mut assembler = ItemAssembler::new(format, Transport::Sse, limits, selection);
    let mut events = Vec::new();
    let mut last = 0;
    for &cut in cuts.iter().chain(std::iter::once(&input.len())) {
        events.extend(assembler.push(&input[last..cut], now));
        last = cut;
    }
    events.extend(assembler.finish(now));
    events
}

fn run_all(format: WireFormat, input: &[u8], now: Instant) -> Vec<AssemblyEvent> {
    run(
        format,
        ItemSelection::ALL,
        AssemblyLimits::default(),
        input,
        &[],
        now,
    )
}

fn frames(events: &[AssemblyEvent]) -> Vec<&FrameRecord> {
    events
        .iter()
        .filter_map(|event| match event {
            AssemblyEvent::Frame(frame) => Some(frame),
            _ => None,
        })
        .collect()
}

fn completed(events: &[AssemblyEvent]) -> Vec<Arc<LogicalItem>> {
    events
        .iter()
        .filter_map(|event| match event {
            AssemblyEvent::ItemCompleted(item) => Some(item.clone()),
            _ => None,
        })
        .collect()
}

fn failures(events: &[AssemblyEvent]) -> Vec<ItemFailure> {
    events
        .iter()
        .filter_map(|event| match event {
            AssemblyEvent::ItemFailed(failure) => Some(failure.clone()),
            _ => None,
        })
        .collect()
}

fn conflicts(events: &[AssemblyEvent]) -> Vec<ItemRef> {
    events
        .iter()
        .filter_map(|event| match event {
            AssemblyEvent::RepresentationConflict { item, .. } => Some(*item),
            _ => None,
        })
        .collect()
}

/// Invariant 1: frames are contiguous and re-concatenate to the input.
fn assert_lossless(events: &[AssemblyEvent], input: &[u8]) -> TestResult {
    let mut offset = 0;
    let mut rebuilt = Vec::with_capacity(input.len());
    for frame in frames(events) {
        if frame.span.start != offset || frame.span.len() != frame.raw.len() as u64 {
            return Err(format!("{} span {:?} breaks at {offset}", frame.id, frame.span).into());
        }
        offset = frame.span.end;
        rebuilt.extend_from_slice(&frame.raw);
    }
    if rebuilt != input {
        return Err(format!("frames rebuild {} of {} bytes", rebuilt.len(), input.len()).into());
    }
    Ok(())
}

/// Invariant 3: a consumer that admits every frame into a [`ReleaseGate`] and
/// resolves every completed or failed item releases all frames, in stream
/// order, and never releases a frame carrying an item that is unresolved at
/// that moment. Also checks invariant 2's bookkeeping: an item is never both
/// completed and failed, and is completed at most once.
fn assert_release_order(events: &[AssemblyEvent]) -> TestResult {
    let mut gate = ReleaseGate::new();
    let mut resolved: HashSet<ItemRef> = HashSet::new();
    let mut completed_once: HashSet<ItemRef> = HashSet::new();
    let mut released: Vec<FrameRecord> = Vec::new();
    let mut check = |batch: Vec<FrameRecord>, resolved: &HashSet<ItemRef>| -> TestResult {
        for frame in batch {
            if let Some(open) = frame.carries.iter().find(|c| !resolved.contains(&c.item)) {
                return Err(format!("{} released while {} unresolved", frame.id, open.item).into());
            }
            released.push(frame);
        }
        Ok(())
    };
    for event in events {
        match event {
            AssemblyEvent::Frame(frame) => {
                let batch = gate.admit(frame.clone());
                check(batch, &resolved)?;
            }
            AssemblyEvent::ItemCompleted(item) => {
                if !completed_once.insert(item.item_ref) || resolved.contains(&item.item_ref) {
                    return Err(format!("{} completed after resolution", item.item_ref).into());
                }
                resolved.insert(item.item_ref);
                let batch = gate.resolve(item.item_ref);
                check(batch, &resolved)?;
            }
            AssemblyEvent::ItemFailed(failure) => {
                if completed_once.contains(&failure.item) || !resolved.insert(failure.item) {
                    return Err(format!("{} failed after resolution", failure.item).into());
                }
                let batch = gate.resolve(failure.item);
                check(batch, &resolved)?;
            }
            _ => {}
        }
    }
    if gate.held_frames() != 0 || gate.held_bytes() != 0 {
        return Err(format!("{} frames never released", gate.held_frames()).into());
    }
    let ids: Vec<u64> = released.iter().map(|f| f.id.0).collect();
    let expected: Vec<u64> = frames(events).iter().map(|f| f.id.0).collect();
    if ids != expected {
        return Err("frames released out of stream order".into());
    }
    // Every item a frame carried was eventually resolved.
    let carried: BTreeSet<ItemRef> =
        frames(events).iter().flat_map(|f| f.carries.iter().map(|c| c.item)).collect();
    if let Some(item) = carried.iter().find(|item| !resolved.contains(item)) {
        return Err(format!("{item} was buffered but never resolved").into());
    }
    Ok(())
}

/// The completed items of two runs describe the same logical items.
fn assert_equivalent_items(
    label: &str,
    events: &[AssemblyEvent],
    baseline: &[Arc<LogicalItem>],
) -> TestResult {
    let items = completed(events);
    if items.len() != baseline.len() || items.iter().zip(baseline).any(|(a, b)| !a.equivalent(b)) {
        return Err(format!("{label}: items {items:#?} differ from {baseline:#?}").into());
    }
    if !failures(events).is_empty() {
        return Err(format!("{label}: unexpected failures {:?}", failures(events)).into());
    }
    Ok(())
}

/// SplitMix64, so every partition is reproducible.
struct SplitMix(u64);

impl SplitMix {
    fn below(&mut self, bound: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % bound as u64) as usize
    }
}

/// Every partition the review replays: all single cuts for small inputs (the
/// cuts one byte either side of, and at, every frame boundary otherwise,
/// which is where a CR can be separated from its LF), byte-at-a-time, and
/// `random` seeded partitions mixing sparse and dense cuts.
fn partitions(
    input_len: usize,
    boundaries: &[usize],
    rng: &mut SplitMix,
    random: usize,
) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    if input_len <= 3000 {
        out.extend((0..=input_len).map(|cut| vec![cut]));
    } else {
        for &boundary in boundaries {
            for cut in boundary.saturating_sub(1)..=(boundary + 1).min(input_len) {
                out.push(vec![cut]);
            }
        }
    }
    out.push((1..input_len).collect());
    for _ in 0..random {
        let count = 1 + rng.below(input_len / 8 + 1);
        let mut cuts: Vec<usize> = (0..count).map(|_| rng.below(input_len + 1)).collect();
        cuts.sort_unstable();
        cuts.dedup();
        out.push(cuts);
    }
    out
}

/// Replay `input` under every partition; each run must equal the whole-body
/// run, which itself must be lossless and release-ordered.
fn assert_fragmentation_invariant(
    label: &str,
    format: WireFormat,
    input: &[u8],
    rng: &mut SplitMix,
    now: Instant,
) -> Result<(Vec<AssemblyEvent>, usize), Box<dyn Error>> {
    let reference = run_all(format, input, now);
    assert_lossless(&reference, input).map_err(|e| format!("{label}: {e}"))?;
    assert_release_order(&reference).map_err(|e| format!("{label}: {e}"))?;
    let boundaries: Vec<usize> = frames(&reference).iter().map(|f| f.span.end as usize).collect();
    let partitions = partitions(input.len(), &boundaries, rng, 12);
    for cuts in &partitions {
        let events = run(
            format,
            ItemSelection::ALL,
            AssemblyLimits::default(),
            input,
            cuts,
            now,
        );
        if events != reference {
            return Err(format!("{label}: cuts {cuts:?} changed the events").into());
        }
    }
    Ok((reference, partitions.len()))
}

// ------------------------------------------------------------ SSE variants

/// Line terminator policy for re-emitting an LF fixture.
#[derive(Clone, Copy, Debug)]
enum Eol {
    Lf,
    CrLf,
    Cr,
    /// Rotate LF, CRLF, CR line by line.
    Mixed,
}

struct Variant {
    eol: Eol,
    bom: bool,
    /// Pretty-print every JSON payload over multiple `data:` lines.
    multiline_data: bool,
    /// Add `id:` and `retry:` fields to every event.
    id_retry: bool,
    /// Add an `event:` field to events that have none.
    event_field: bool,
    /// Insert a comment block, and an empty block, between events.
    comments: bool,
}

const PLAIN: Variant = Variant {
    eol: Eol::Lf,
    bom: false,
    multiline_data: false,
    id_retry: false,
    event_field: false,
    comments: false,
};

/// Re-emit `text` under `variant`. Returns the bytes and how many comment and
/// empty blocks were inserted.
fn render(text: &str, variant: &Variant) -> (Vec<u8>, usize) {
    let mut lines: Vec<String> = Vec::new();
    let mut extra_blocks = 0;
    for (n, block) in blocks(text).into_iter().enumerate() {
        if variant.comments && n > 0 {
            lines.push(format!(": keep-alive {n}"));
            lines.push(String::new());
            // An empty block: one more blank line dispatches nothing.
            lines.push(String::new());
            extra_blocks += 2;
        }
        let has_event = block.iter().any(|l| l.starts_with("event:"));
        if variant.event_field && !has_event {
            lines.push("event:message".to_owned());
        }
        for line in block {
            match line.strip_prefix("data: ") {
                Some(data) if variant.multiline_data && data != "[DONE]" => {
                    let value: serde_json::Value =
                        serde_json::from_str(data).expect("fixture data is JSON");
                    let pretty = serde_json::to_string_pretty(&value).expect("re-encode");
                    for (k, part) in pretty.lines().enumerate() {
                        // Alternate the optional space after the colon.
                        if k % 2 == 0 {
                            lines.push(format!("data: {part}"));
                        } else {
                            lines.push(format!("data:{part}"));
                        }
                    }
                }
                _ => lines.push(line.to_owned()),
            }
        }
        if variant.id_retry {
            lines.push(format!("id: evt-{n}"));
            lines.push("retry: 1500".to_owned());
            lines.push("id".to_owned());
        }
        lines.push(String::new());
    }
    let mut out = Vec::new();
    if variant.bom {
        out.extend_from_slice(b"\xEF\xBB\xBF");
    }
    let mut previous: &[u8] = b"";
    for (k, line) in lines.iter().enumerate() {
        out.extend_from_slice(line.as_bytes());
        let mut eol: &[u8] = match variant.eol {
            Eol::Lf => b"\n",
            Eol::CrLf => b"\r\n",
            Eol::Cr => b"\r",
            Eol::Mixed => [&b"\n"[..], b"\r\n", b"\r"][k % 3],
        };
        // A blank line's LF right after a CR-terminated line would form one
        // CRLF terminator and erase the blank line; use CRLF there instead.
        if line.is_empty() && previous == b"\r" && eol == b"\n" {
            eol = b"\r\n";
        }
        out.extend_from_slice(eol);
        previous = eol;
    }
    (out, extra_blocks)
}

// ================================================================== tests

/// Every SSE fixture re-emitted with every terminator mix, a BOM, multi-line
/// `data:`, `id:`/`retry:` fields, `event:` lines, comments, and empty blocks
/// assembles into the same items as the plain fixture, and stays lossless,
/// release-ordered, and fragmentation-invariant.
#[test]
fn sse_framing_variants_assemble_identical_items_under_every_split() {
    run_logged(
        "sse_framing_variants_assemble_identical_items_under_every_split",
        |log| {
            let now = Instant::now();
            let mut rng = SplitMix(0x5EED_A11A_2026_1001);
            let variants = [
                (
                    "crlf",
                    Variant {
                        eol: Eol::CrLf,
                        ..PLAIN
                    },
                ),
                (
                    "cr",
                    Variant {
                        eol: Eol::Cr,
                        ..PLAIN
                    },
                ),
                (
                    "mixed",
                    Variant {
                        eol: Eol::Mixed,
                        ..PLAIN
                    },
                ),
                ("bom", Variant { bom: true, ..PLAIN }),
                (
                    "multiline-data",
                    Variant {
                        multiline_data: true,
                        ..PLAIN
                    },
                ),
                (
                    "fields",
                    Variant {
                        id_retry: true,
                        event_field: true,
                        comments: true,
                        ..PLAIN
                    },
                ),
                (
                    "everything",
                    Variant {
                        eol: Eol::Mixed,
                        bom: true,
                        multiline_data: true,
                        id_retry: true,
                        event_field: true,
                        comments: true,
                    },
                ),
            ];
            let mut runs = 0;
            for fixture in SSE_FIXTURES {
                let (plain, _) = render(fixture.text, &PLAIN);
                let baseline_events = run_all(fixture.format, &plain, now);
                let baseline = completed(&baseline_events);
                let baseline_failures = failures(&baseline_events);
                if baseline.is_empty() {
                    return Err(format!("{}: no items", fixture.name).into());
                }
                for (label, variant) in &variants {
                    let (input, extra_blocks) = render(fixture.text, variant);
                    let label = format!("{} [{label}]", fixture.name);
                    let (events, count) = assert_fragmentation_invariant(
                        &label,
                        fixture.format,
                        &input,
                        &mut rng,
                        now,
                    )?;
                    runs += count;
                    if baseline_failures.is_empty() {
                        assert_equivalent_items(&label, &events, &baseline)?;
                    } else {
                        // The max_tokens fixture: the same items complete and
                        // the same items fail for the same reason.
                        let failed = failures(&events);
                        let same = completed(&events).len() == baseline.len()
                            && completed(&events)
                                .iter()
                                .zip(&baseline)
                                .all(|(a, b)| a.equivalent(b))
                            && failed.len() == baseline_failures.len()
                            && failed.iter().zip(&baseline_failures).all(|(a, b)| {
                                a.item == b.item && a.kind == b.kind && a.identity == b.identity
                            });
                        if !same {
                            return Err(
                                format!("{label}: {failed:?} vs {baseline_failures:?}").into()
                            );
                        }
                    }
                    // Comment and empty blocks are preserved as their own
                    // frames and carry no item.
                    let comments: Vec<_> = frames(&events)
                        .into_iter()
                        .filter(|f| f.kind == FrameKind::Comment)
                        .collect();
                    if comments.len() != extra_blocks
                        || comments.iter().any(|f| !f.carries.is_empty())
                    {
                        return Err(format!(
                            "{label}: {} comment frames, expected {extra_blocks}",
                            comments.len()
                        )
                        .into());
                    }
                    // A BOM stays in the first frame's raw bytes.
                    if variant.bom
                        && !frames(&events)
                            .first()
                            .is_some_and(|f| f.raw.starts_with(b"\xEF\xBB\xBF"))
                    {
                        return Err(format!("{label}: BOM not kept in the first frame").into());
                    }
                }
                writeln!(
                    log,
                    "{}: {} variants identical",
                    fixture.name,
                    variants.len()
                )?;
            }
            writeln!(log, "total partitions replayed: {runs}")?;
            Ok(())
        },
    );
}

/// Explicit cuts inside every multi-byte UTF-8 character of the fixtures
/// (`é`, `✓`) leave the events unchanged, also in CR-only framing where the
/// cut can additionally separate a CR from the next line.
#[test]
fn splits_inside_utf8_characters_do_not_change_items() {
    run_logged("splits_inside_utf8_characters_do_not_change_items", |log| {
        let now = Instant::now();
        let mut checked = 0;
        for fixture in SSE_FIXTURES {
            for variant in [
                PLAIN,
                Variant {
                    eol: Eol::Cr,
                    ..PLAIN
                },
            ] {
                let (input, _) = render(fixture.text, &variant);
                let reference = run_all(fixture.format, &input, now);
                let inside: Vec<usize> =
                    (1..input.len()).filter(|&i| input[i] & 0xC0 == 0x80).collect();
                for &cut in &inside {
                    let events = run(
                        fixture.format,
                        ItemSelection::ALL,
                        AssemblyLimits::default(),
                        &input,
                        &[cut],
                        now,
                    );
                    if events != reference {
                        return Err(
                            format!("{}: cut {cut} inside a character", fixture.name).into()
                        );
                    }
                }
                // All of them at once.
                let events = run(
                    fixture.format,
                    ItemSelection::ALL,
                    AssemblyLimits::default(),
                    &input,
                    &inside,
                    now,
                );
                if events != reference {
                    return Err(format!("{}: every in-character cut at once", fixture.name).into());
                }
                checked += inside.len();
            }
        }
        if checked == 0 {
            return Err("fixtures lost their multi-byte characters".into());
        }
        writeln!(log, "{checked} in-character cuts")?;
        Ok(())
    });
}

/// An event type the decoder does not model, arriving between and inside two
/// open parallel calls without naming either, is preserved verbatim and fails
/// nothing; one naming an open call fails only that call.
#[test]
fn unknown_events_between_parallel_calls_are_kept_and_scoped() {
    run_logged(
        "unknown_events_between_parallel_calls_are_kept_and_scoped",
        |log| {
            let now = Instant::now();
            let fixture = sse_fixture("openai_responses_interleaved.sse");
            let baseline = completed(&run_all(fixture.format, fixture.text.as_bytes(), now));
            let unnamed = "event: response.future_feature.delta\ndata: {\"type\":\"response.future_feature.delta\",\"sequence_number\":999,\"payload\":{\"x\":[1,2]}}\n\n";
            let untyped = "data: {\"note\":\"no type\"}\n\n";
            let mut text = String::new();
            for block in fixture.text.split_inclusive("\n\n") {
                text.push_str(block);
                if block.contains("function_call_arguments.delta") {
                    text.push_str(unnamed);
                    text.push_str(untyped);
                }
            }
            let events = run_all(fixture.format, text.as_bytes(), now);
            assert_lossless(&events, text.as_bytes())?;
            assert_release_order(&events)?;
            assert_equivalent_items("unnamed unknown events", &events, &baseline)?;
            let unknown = frames(&events)
                .into_iter()
                .filter(|f| matches!(f.kind, FrameKind::UnknownEvent { .. }))
                .count();
            if unknown == 0 || unknown % 2 != 0 {
                return Err(format!("{unknown} unknown frames").into());
            }

            // The same unknown type naming the first open call's item_id.
            let first_id = baseline[0].identity.item_id.clone().ok_or("no item id")?;
            let named = format!(
                "event: response.future_feature.delta\ndata: {{\"type\":\"response.future_feature.delta\",\"item_id\":\"{first_id}\",\"output_index\":0}}\n\n"
            );
            let mut text = String::new();
            let mut inserted = false;
            for block in fixture.text.split_inclusive("\n\n") {
                text.push_str(block);
                if !inserted && block.contains("function_call_arguments.delta") {
                    text.push_str(&named);
                    inserted = true;
                }
            }
            let events = run_all(fixture.format, text.as_bytes(), now);
            assert_lossless(&events, text.as_bytes())?;
            assert_release_order(&events)?;
            let failed = failures(&events);
            let survivors = completed(&events);
            if failed.len() != 1
                || failed[0].identity.item_id.as_deref() != Some(first_id.as_str())
                || !matches!(
                    failed[0].kind,
                    ItemFailureKind::UnknownRepresentation { .. }
                )
                || survivors.len() != 1
                || !survivors[0].equivalent(&baseline[1])
            {
                return Err(format!("named unknown event: {failed:?}, {survivors:?}").into());
            }
            writeln!(
                log,
                "unknown events preserved; named one fails only its item"
            )?;
            Ok(())
        },
    );
}

/// A provider `call_id` reused by a second, concurrently streamed call fails
/// only the second call, in Chat (same id at a different `index`) and in
/// Anthropic (same `toolu_` id on a later block).
#[test]
fn reused_call_ids_fail_only_the_later_call() {
    run_logged("reused_call_ids_fail_only_the_later_call", |log| {
        let now = Instant::now();
        for (name, first, second) in [
            (
                "openai_chat_interleaved.sse",
                "call_Qw3PnVb8XkT2rM5sLd9hJf1Z",
                "call_H7cLz2QmVn4Rk8TsWy1pBx6D",
            ),
            (
                "anthropic_messages_tools.sse",
                "toolu_01Hq7VnK3mX9pL2rT6wY4zB8",
                "toolu_01Rz4MpW8nQ2kV6tX1yC5sD3",
            ),
        ] {
            let fixture = sse_fixture(name);
            let text = fixture.text.replace(second, first);
            let events = run_all(fixture.format, text.as_bytes(), now);
            assert_lossless(&events, text.as_bytes())?;
            assert_release_order(&events)?;
            let failed = failures(&events);
            let tools: Vec<_> =
                completed(&events).into_iter().filter(|i| i.tool_call().is_some()).collect();
            if failed.len() != 1
                || failed[0].kind
                    != (ItemFailureKind::IdentifierConflict {
                        identifier: first.to_owned(),
                    })
                || tools.len() != 1
                || tools[0].identity.call_id.as_deref() != Some(first)
                || tools[0].item_ref >= failed[0].item
            {
                return Err(format!("{name}: {failed:?} / {tools:?}").into());
            }
            writeln!(log, "{name}: reused call_id fails only the later call")?;
        }
        Ok(())
    });
}

/// A `response.completed` copy that disagrees with a completed call reports a
/// conflict without changing the immutable item; a disagreeing
/// `function_call_arguments.done` before completion fails the item.
#[test]
fn conflicting_repeated_representations_are_reported() {
    run_logged("conflicting_repeated_representations_are_reported", |log| {
        let now = Instant::now();
        let fixture = sse_fixture("openai_responses_interleaved.sse");
        let baseline = completed(&run_all(fixture.format, fixture.text.as_bytes(), now));
        // Change the arguments only inside response.completed.
        let mut text = String::new();
        let mut changed = 0;
        for block in fixture.text.split_inclusive("\n\n") {
            if block.starts_with("event: response.completed") {
                let replaced = block.replace("pending", "completed");
                changed += usize::from(replaced != block);
                text.push_str(&replaced);
            } else {
                text.push_str(block);
            }
        }
        if changed != 1 {
            return Err("fixture lost its update_plan echo".into());
        }
        let events = run_all(fixture.format, text.as_bytes(), now);
        assert_lossless(&events, text.as_bytes())?;
        assert_release_order(&events)?;
        let items = completed(&events);
        let conflicted = conflicts(&events);
        let plan = baseline
            .iter()
            .find(|i| i.tool_call().is_some_and(|c| c.name == "update_plan"))
            .ok_or("no update_plan")?;
        if items != baseline || conflicted != [plan.item_ref] || !failures(&events).is_empty() {
            return Err(format!("echo conflict: {conflicted:?} {:?}", failures(&events)).into());
        }

        // Change the arguments only inside function_call_arguments.done.
        let mut text = String::new();
        for block in fixture.text.split_inclusive("\n\n") {
            if block.starts_with("event: response.function_call_arguments.done")
                && block.contains("pending")
            {
                text.push_str(&block.replace("pending", "completed"));
            } else {
                text.push_str(block);
            }
        }
        let events = run_all(fixture.format, text.as_bytes(), now);
        assert_release_order(&events)?;
        let failed = failures(&events);
        if failed.len() != 1
            || failed[0].item != plan.item_ref
            || !matches!(
                failed[0].kind,
                ItemFailureKind::InconsistentRepresentation { .. }
            )
            || completed(&events).iter().any(|i| i.item_ref == plan.item_ref)
        {
            return Err(format!("done mismatch: {failed:?}").into());
        }
        writeln!(log, "echo conflict reported; done mismatch fails the item")?;
        Ok(())
    });
}

/// An Anthropic tool_use block whose `content_block_stop` never arrives
/// before `message_delta` fails as truncated; the earlier block, proven
/// complete by the later block's start, still completes.
#[test]
fn anthropic_block_without_stop_fails_at_message_delta() {
    run_logged(
        "anthropic_block_without_stop_fails_at_message_delta",
        |log| {
            let now = Instant::now();
            let fixture = sse_fixture("anthropic_messages_tools.sse");
            let stop = "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":3}\n\n";
            if !fixture.text.contains(stop) {
                return Err("fixture lost its last block stop".into());
            }
            let text = fixture.text.replacen(stop, "", 1);
            let events = run_all(fixture.format, text.as_bytes(), now);
            assert_lossless(&events, text.as_bytes())?;
            assert_release_order(&events)?;
            let failed = failures(&events);
            let tools: Vec<_> = completed(&events)
                .into_iter()
                .filter_map(|i| i.tool_call().map(|c| c.name.clone()))
                .collect();
            if failed.len() != 1
                || failed[0].identity.call_id.as_deref() != Some("toolu_01Rz4MpW8nQ2kV6tX1yC5sD3")
                || !matches!(&failed[0].kind, ItemFailureKind::Truncated { detail } if detail.contains("content_block_stop"))
                || tools != ["Bash"]
            {
                return Err(format!("missing stop: {failed:?}, completed {tools:?}").into());
            }
            // `model_context_window_exceeded` is a cutoff like max_tokens.
            let cut = fixture.text.replace(
                "\"stop_reason\":\"tool_use\"",
                "\"stop_reason\":\"model_context_window_exceeded\"",
            );
            if cut == fixture.text {
                return Err("fixture lost its stop_reason".into());
            }
            let events = run_all(fixture.format, cut.as_bytes(), now);
            let failed = failures(&events);
            if failed.len() != 1
                || failed[0].identity.call_id.as_deref() != Some("toolu_01Rz4MpW8nQ2kV6tX1yC5sD3")
                || !matches!(&failed[0].kind, ItemFailureKind::Truncated { .. })
            {
                return Err(format!("context window cutoff: {failed:?}").into());
            }
            writeln!(
                log,
                "missing stop and context-window cutoff fail only the last block"
            )?;
            Ok(())
        },
    );
}

/// With two Chat choices, `finish_reason: length` on one choice fails only
/// that choice's items; the other choice's call completes.
#[test]
fn chat_length_cutoff_is_scoped_to_its_choice() {
    run_logged("chat_length_cutoff_is_scoped_to_its_choice", |log| {
        let now = Instant::now();
        let chunk = |choice: u32, delta: serde_json::Value, finish: Option<&str>| {
            let body = serde_json::json!({
                "id": "chatcmpl-two", "object": "chat.completion.chunk", "created": 1,
                "model": "m",
                "choices": [{"index": choice, "delta": delta, "finish_reason": finish}],
            });
            format!("data: {body}\n\n")
        };
        let call = |id: &str, name: &str| {
            serde_json::json!({"tool_calls": [{"index": 0, "id": id, "type": "function",
                "function": {"name": name, "arguments": ""}}]})
        };
        let args = |text: &str| serde_json::json!({"tool_calls": [{"index": 0, "function": {"arguments": text}}]});
        let stream = chunk(0, call("call_a", "shell"), None)
            + &chunk(1, call("call_b", "shell"), None)
            + &chunk(0, args("{\"command\":[\"ls"), None)
            + &chunk(1, args("{\"command\":[\"pwd\"]}"), None)
            + &chunk(1, serde_json::json!({}), Some("tool_calls"))
            + &chunk(0, serde_json::json!({}), Some("length"))
            + "data: [DONE]\n\n";
        let mut rng = SplitMix(7);
        let (events, _) = assert_fragmentation_invariant(
            "two choices",
            WireFormat::OpenAiChatCompletions,
            stream.as_bytes(),
            &mut rng,
            now,
        )?;
        let failed = failures(&events);
        let done = completed(&events);
        if failed.len() != 1
            || failed[0].identity.call_id.as_deref() != Some("call_a")
            || failed[0].kind
                != (ItemFailureKind::Truncated {
                    detail: "finish_reason length".to_owned(),
                })
            || done.len() != 1
            || done[0].identity.call_id.as_deref() != Some("call_b")
            || done[0].identity.position.choice != 1
        {
            return Err(format!("{failed:?} / {done:?}").into());
        }
        writeln!(log, "length cutoff scoped to choice 0")?;
        Ok(())
    });
}

/// JSON depth and token limits are exclusive bounds on the streamed
/// arguments: exactly the limit completes, one more fails typed. A stream
/// truncated exactly at the end of the frame that brings an item to its byte
/// limit fails as truncated, never as complete.
#[test]
fn limits_are_exact_at_the_boundary() {
    run_logged("limits_are_exact_at_the_boundary", |log| {
        let now = Instant::now();
        let stream = |args: &str| {
            let chunk = |delta: serde_json::Value, finish: Option<&str>| {
                let body = serde_json::json!({
                    "id": "chatcmpl-l", "object": "chat.completion.chunk", "created": 1,
                    "model": "m",
                    "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
                });
                format!("data: {body}\n\n")
            };
            let mut out = chunk(
                serde_json::json!({"tool_calls": [{"index": 0, "id": "call_l", "type": "function",
                    "function": {"name": "shell", "arguments": ""}}]}),
                None,
            );
            for part in args.as_bytes().chunks(7) {
                let part = std::str::from_utf8(part).expect("ASCII arguments");
                out += &chunk(
                    serde_json::json!({"tool_calls": [{"index": 0, "function": {"arguments": part}}]}),
                    None,
                );
            }
            out + &chunk(serde_json::json!({}), Some("tool_calls"))
        };
        // Depth: 8 nested objects. Tokens: a 200-number array, so the
        // argument document has far more tokens than any single chunk frame
        // (frames are metered against the same limit).
        let deep = format!("{}1{}", "{\"a\":".repeat(8), "}".repeat(8));
        let wide = format!(
            "{{\"v\":[{}]}}",
            (0..200).map(|n| n.to_string()).collect::<Vec<_>>().join(",")
        );
        let mut meter = ah_active_proxy::JsonShapeMeter::new();
        meter.feed(wide.as_bytes(), 64, u64::MAX)?;
        let tokens = meter.tokens();
        if tokens != 405 {
            return Err(format!("wide arguments have {tokens} tokens").into());
        }
        for (args, limits, ok, kind) in [
            (
                &deep,
                AssemblyLimits {
                    max_json_depth: 8,
                    ..Default::default()
                },
                true,
                None,
            ),
            (
                &deep,
                AssemblyLimits {
                    max_json_depth: 7,
                    ..Default::default()
                },
                false,
                Some(LimitViolation {
                    limit: LimitKind::JsonDepth,
                    maximum: 7,
                    observed: 8,
                }),
            ),
            (
                &wide,
                AssemblyLimits {
                    max_json_tokens: tokens,
                    ..Default::default()
                },
                true,
                None,
            ),
            (
                &wide,
                AssemblyLimits {
                    max_json_tokens: tokens - 1,
                    ..Default::default()
                },
                false,
                Some(LimitViolation {
                    limit: LimitKind::JsonTokens,
                    maximum: tokens - 1,
                    observed: tokens,
                }),
            ),
        ] {
            let input = stream(args);
            let events = run(
                WireFormat::OpenAiChatCompletions,
                ItemSelection::TOOL_CALLS,
                limits,
                input.as_bytes(),
                &[],
                now,
            );
            assert_release_order(&events)?;
            let failed = failures(&events);
            let good = completed(&events).len() == 1 && failed.is_empty();
            let bad = completed(&events).is_empty()
                && failed.len() == 1
                && Some(&failed[0].kind) == kind.map(ItemFailureKind::LimitExceeded).as_ref();
            if (ok && !good) || (!ok && !bad) {
                return Err(format!("{limits:?}: {failed:?}").into());
            }
        }

        // Byte limit: find the frame that brings the call to its total, cut
        // the stream right after it, and check the call is never completed.
        let input = stream(&deep);
        let whole = run(
            WireFormat::OpenAiChatCompletions,
            ItemSelection::TOOL_CALLS,
            AssemblyLimits::default(),
            input.as_bytes(),
            &[],
            now,
        );
        let item = completed(&whole).pop().ok_or("no call")?;
        let exact = AssemblyLimits {
            max_item_bytes: item.buffered_bytes,
            ..Default::default()
        };
        let last_delta = item
            .representations
            .iter()
            .rev()
            .find(|r| r.role == ah_active_proxy::RepresentationRole::Delta)
            .ok_or("no delta")?;
        let cut = frames(&whole)[last_delta.frame.0 as usize].span.end as usize;
        let events = run(
            WireFormat::OpenAiChatCompletions,
            ItemSelection::TOOL_CALLS,
            exact,
            &input.as_bytes()[..cut],
            &[],
            now,
        );
        assert_lossless(&events, &input.as_bytes()[..cut])?;
        let failed = failures(&events);
        if !completed(&events).is_empty()
            || failed.len() != 1
            || !matches!(failed[0].kind, ItemFailureKind::Truncated { .. })
        {
            return Err(format!("truncated at the byte limit: {failed:?}").into());
        }
        // A limit that the call's terminal frame exceeds fails the call with
        // the first value over the limit; it is never completed.
        let finish_frame = item.representations.last().ok_or("no terminal")?.frame;
        let finish_len = frames(&whole)[finish_frame.0 as usize].raw.len() as u64;
        let below = AssemblyLimits {
            max_item_bytes: item.buffered_bytes - finish_len,
            ..Default::default()
        };
        let events = run(
            WireFormat::OpenAiChatCompletions,
            ItemSelection::TOOL_CALLS,
            below,
            input.as_bytes(),
            &[],
            now,
        );
        assert_lossless(&events, input.as_bytes())?;
        assert_release_order(&events)?;
        let failed = failures(&events);
        if !completed(&events).is_empty()
            || failed.len() != 1
            || failed[0].kind
                != ItemFailureKind::LimitExceeded(LimitViolation {
                    limit: LimitKind::ItemBytes,
                    maximum: below.max_item_bytes,
                    observed: item.buffered_bytes,
                })
            || failed[0].detected_at != Some(finish_frame)
        {
            return Err(format!("terminal frame over the byte limit: {failed:?}").into());
        }
        // The full stream under exactly the call's size completes it.
        let events = run(
            WireFormat::OpenAiChatCompletions,
            ItemSelection::TOOL_CALLS,
            exact,
            input.as_bytes(),
            &[],
            now,
        );
        if completed(&events) != [item] {
            return Err("an item of exactly the byte limit did not complete".into());
        }
        writeln!(log, "depth, token, and byte limits exact at the boundary")?;
        Ok(())
    });
}

/// For every SSE fixture, every prefix ending at or inside every frame (plus
/// a byte either side of every boundary) never completes a partial item, and
/// stays lossless and release-ordered.
#[test]
fn no_prefix_ever_completes_a_partial_item() {
    run_logged("no_prefix_ever_completes_a_partial_item", |log| {
        let now = Instant::now();
        let mut prefixes = 0;
        for fixture in SSE_FIXTURES {
            for variant in [
                PLAIN,
                Variant {
                    eol: Eol::Mixed,
                    ..PLAIN
                },
            ] {
                let (input, _) = render(fixture.text, &variant);
                let whole = completed(&run_all(fixture.format, &input, now));
                let reference = run_all(fixture.format, &input, now);
                let mut cuts: BTreeSet<usize> = BTreeSet::new();
                for frame in frames(&reference) {
                    let (start, end) = (frame.span.start as usize, frame.span.end as usize);
                    cuts.extend([start + 1, (start + end) / 2, end.saturating_sub(1), end]);
                    cuts.insert((end + 1).min(input.len()));
                }
                for cut in cuts {
                    let prefix = &input[..cut];
                    let events = run_all(fixture.format, prefix, now);
                    assert_lossless(&events, prefix)
                        .map_err(|e| format!("{} at {cut}: {e}", fixture.name))?;
                    assert_release_order(&events)
                        .map_err(|e| format!("{} at {cut}: {e}", fixture.name))?;
                    for item in completed(&events) {
                        let full = whole.iter().find(|w| w.item_ref == item.item_ref);
                        if !full.is_some_and(|w| w.body == item.body && w.identity == item.identity)
                        {
                            return Err(format!(
                                "{} cut at {cut}: {} completed partially",
                                fixture.name, item.item_ref
                            )
                            .into());
                        }
                    }
                    prefixes += 1;
                }
            }
        }
        writeln!(log, "{prefixes} prefixes, no partial completion")?;
        Ok(())
    });
}

/// Seeded corruption of every SSE fixture (byte flips, inserted and deleted
/// bytes, stray CR/LF, truncated JSON, duplicated and dropped events) never
/// panics (overflow checks are on in test builds), never loses or reorders a
/// byte, and never completes an item after failing it.
#[test]
fn corrupted_streams_never_panic_lose_bytes_or_complete_failed_items() {
    run_logged(
        "corrupted_streams_never_panic_lose_bytes_or_complete_failed_items",
        |log| {
            let now = Instant::now();
            let mut rng = SplitMix(0xC0_22u64 << 32 | 0x2026_1001);
            let mut runs = 0;
            for fixture in SSE_FIXTURES {
                let (base, _) = render(
                    fixture.text,
                    &Variant {
                        eol: Eol::Mixed,
                        ..PLAIN
                    },
                );
                let events_of: Vec<&str> = fixture.text.split_inclusive("\n\n").collect();
                for round in 0..240 {
                    let input: Vec<u8> = match round % 6 {
                        // Flip a few bytes.
                        0 => {
                            let mut bytes = base.clone();
                            for _ in 0..1 + rng.below(4) {
                                let at = rng.below(bytes.len());
                                bytes[at] ^= 1 << rng.below(8);
                            }
                            bytes
                        }
                        // Insert stray terminators and quotes.
                        1 => {
                            let mut bytes = base.clone();
                            for _ in 0..1 + rng.below(4) {
                                let at = rng.below(bytes.len() + 1);
                                let byte = [b'\r', b'\n', b'"', b'{', b':'][rng.below(5)];
                                bytes.insert(at, byte);
                            }
                            bytes
                        }
                        // Delete a byte range.
                        2 => {
                            let mut bytes = base.clone();
                            let at = rng.below(bytes.len());
                            let len = 1 + rng.below(64);
                            bytes.drain(at..(at + len).min(bytes.len()));
                            bytes
                        }
                        // Duplicate one event.
                        3 => {
                            let k = rng.below(events_of.len());
                            let mut text = String::new();
                            for (n, event) in events_of.iter().enumerate() {
                                text.push_str(event);
                                if n == k {
                                    text.push_str(event);
                                }
                            }
                            text.into_bytes()
                        }
                        // Drop one event.
                        4 => {
                            let k = rng.below(events_of.len());
                            events_of
                                .iter()
                                .enumerate()
                                .filter(|(n, _)| *n != k)
                                .flat_map(|(_, event)| event.bytes())
                                .collect()
                        }
                        // Swap two adjacent events.
                        _ => {
                            let k = rng.below(events_of.len().saturating_sub(1).max(1));
                            let mut order: Vec<&str> = events_of.clone();
                            if k + 1 < order.len() {
                                order.swap(k, k + 1);
                            }
                            order.concat().into_bytes()
                        }
                    };
                    let cuts = {
                        let count = rng.below(input.len() / 16 + 2);
                        let mut cuts: Vec<usize> =
                            (0..count).map(|_| rng.below(input.len() + 1)).collect();
                        cuts.sort_unstable();
                        cuts.dedup();
                        cuts
                    };
                    let label = format!("{} round {round}", fixture.name);
                    let events = catch_unwind(AssertUnwindSafe(|| {
                        run(
                            fixture.format,
                            ItemSelection::ALL,
                            AssemblyLimits::default(),
                            &input,
                            &cuts,
                            now,
                        )
                    }))
                    .map_err(|_| format!("{label}: assembler panicked"))?;
                    assert_lossless(&events, &input).map_err(|e| format!("{label}: {e}"))?;
                    assert_release_order(&events).map_err(|e| format!("{label}: {e}"))?;
                    // Fragmentation invariance holds for corrupted input too.
                    let whole = run_all(fixture.format, &input, now);
                    if whole != events {
                        return Err(format!("{label}: cuts {cuts:?} changed the events").into());
                    }
                    runs += 1;
                }
            }
            writeln!(log, "{runs} corrupted streams: no panic, lossless, ordered")?;
            Ok(())
        },
    );
}

/// A tool call that reuses the routing key of an earlier opaque item (a
/// Responses reasoning item's `id`, an Anthropic thinking block's `index`)
/// must not inherit that item's "ignored" route: it fails as an identifier
/// conflict and every later frame of it stays attributed (so it is held until
/// the failure is resolved). A call reusing a completed call's id reports a
/// conflict on the completed call at the restart. Regression for the M2a
/// review finding that such calls streamed unbuffered with no typed decision.
#[test]
fn reused_item_identifiers_never_silently_unbuffer_a_call() {
    run_logged(
        "reused_item_identifiers_never_silently_unbuffer_a_call",
        |log| {
            let now = Instant::now();
            let event = |ty: &str, body: serde_json::Value| {
                let mut body = body;
                body["type"] = serde_json::Value::from(ty);
                format!("event: {ty}\ndata: {body}\n\n")
            };
            let call = |id: &str, call_id: &str, args: &str, status: &str| {
                serde_json::json!({"id": id, "type": "function_call", "status": status,
                    "call_id": call_id, "name": "shell", "arguments": args})
            };
            let reasoning = serde_json::json!({"id": "rs_1", "type": "reasoning", "summary": []});
            let created = event(
                "response.created",
                serde_json::json!({"response": {"id": "resp_dup", "status": "in_progress",
                    "output": []}}),
            );
            let function_call = |id: &str, call_id: &str, index: u32| {
                let args = "{\"command\":[\"ls\"]}";
                event(
                    "response.output_item.added",
                    serde_json::json!({"output_index": index,
                        "item": call(id, call_id, "", "in_progress")}),
                ) + &event(
                    "response.function_call_arguments.delta",
                    serde_json::json!({"item_id": id, "output_index": index, "delta": args}),
                ) + &event(
                    "response.function_call_arguments.done",
                    serde_json::json!({"item_id": id, "output_index": index, "arguments": args}),
                ) + &event(
                    "response.output_item.done",
                    serde_json::json!({"output_index": index,
                        "item": call(id, call_id, args, "completed")}),
                )
            };
            let completed_event = event(
                "response.completed",
                serde_json::json!({"response": {"id": "resp_dup", "status": "completed",
                    "output": []}}),
            );
            let conflict = |item_id: &str, call_id: &str, failure: &ItemFailure| {
                failure.identity.item_id.as_deref() == Some(item_id)
                    && failure.identity.call_id.as_deref() == Some(call_id)
                    && matches!(failure.kind, ItemFailureKind::IdentifierConflict { .. })
            };

            // (a) Streaming: a function call reusing a reasoning item's id.
            let stream = created.clone()
                + &event(
                    "response.output_item.added",
                    serde_json::json!({"output_index": 0, "item": reasoning}),
                )
                + &event(
                    "response.output_item.done",
                    serde_json::json!({"output_index": 0, "item": reasoning}),
                )
                + &function_call("rs_1", "call_x", 1)
                + &completed_event;
            let events = run_all(WireFormat::OpenAiResponses, stream.as_bytes(), now);
            assert_lossless(&events, stream.as_bytes())?;
            assert_release_order(&events)?;
            let failed = failures(&events);
            if failed.len() != 1
                || !conflict("rs_1", "call_x", &failed[0])
                || !completed(&events).is_empty()
            {
                return Err(format!("(a) reasoning id reused by a call: {failed:?}").into());
            }
            // Every frame of the call (its own events, and the argument events
            // naming `item_id` rs_1) carries the failed item.
            let contains =
                |raw: &[u8], needle: &[u8]| raw.windows(needle.len()).any(|w| w == needle);
            let call_frames: Vec<_> = frames(&events)
                .into_iter()
                .filter(|f| {
                    contains(&f.raw, b"call_x") || contains(&f.raw, b"\"item_id\":\"rs_1\"")
                })
                .collect();
            let unattributed = call_frames
                .iter()
                .filter(|f| !f.carries.iter().any(|c| c.item == failed[0].item))
                .count();
            if call_frames.len() != 4 || unattributed != 0 {
                return Err(format!("(a) {unattributed} frames of the call carry nothing").into());
            }
            writeln!(
                log,
                "(a) reasoning id reused by a streamed call: identifier conflict"
            )?;

            // (b) A second call reusing a completed call's id: the first call
            // stays completed and unchanged, and a conflict names it.
            let stream = created.clone()
                + &function_call("fc_1", "call_a", 0)
                + &function_call("fc_1", "call_b", 1)
                + &completed_event;
            let events = run_all(WireFormat::OpenAiResponses, stream.as_bytes(), now);
            assert_lossless(&events, stream.as_bytes())?;
            assert_release_order(&events)?;
            let done = completed(&events);
            let conflicted = conflicts(&events);
            if done.len() != 1
                || done[0].identity.call_id.as_deref() != Some("call_a")
                || conflicted.is_empty()
                || conflicted.iter().any(|item| *item != done[0].item_ref)
            {
                return Err(format!("(b) completed id reused: {done:?} {conflicted:?}").into());
            }
            writeln!(
                log,
                "(b) completed id reused: {} conflicts",
                conflicted.len()
            )?;

            // (c) Anthropic: a tool_use block reusing a thinking block's index.
            let text = sse_fixture("anthropic_messages_tools.sse").text;
            let reindexed = text.replace("\"index\":2", "\"index\":0");
            let events = run_all(WireFormat::AnthropicMessages, reindexed.as_bytes(), now);
            assert_lossless(&events, reindexed.as_bytes())?;
            assert_release_order(&events)?;
            let failed = failures(&events);
            let tools: Vec<_> = completed(&events)
                .into_iter()
                .filter_map(|i| i.tool_call().map(|c| c.name.clone()))
                .collect();
            if failed.len() != 1
                || failed[0].identity.call_id.as_deref() != Some("toolu_01Hq7VnK3mX9pL2rT6wY4zB8")
                || !matches!(failed[0].kind, ItemFailureKind::IdentifierConflict { .. })
                || tools != ["Write"]
            {
                return Err(format!("(c) thinking index reused: {failed:?} / {tools:?}").into());
            }
            writeln!(
                log,
                "(c) thinking index reused by tool_use: identifier conflict"
            )?;

            // (d) Non-streaming Responses body: the same reuse inside
            // `output[]`.
            let body = serde_json::json!({
                "id": "resp_dup", "object": "response", "status": "completed", "error": null,
                "output": [reasoning, call("rs_1", "call_x", "{}", "completed")],
            })
            .to_string();
            let mut assembler = ItemAssembler::new(
                WireFormat::OpenAiResponses,
                Transport::Json,
                AssemblyLimits::default(),
                ItemSelection::ALL,
            );
            let mut events = assembler.push(body.as_bytes(), now);
            events.extend(assembler.finish(now));
            assert_lossless(&events, body.as_bytes())?;
            let failed = failures(&events);
            if failed.len() != 1
                || !conflict("rs_1", "call_x", &failed[0])
                || !completed(&events).is_empty()
            {
                return Err(format!("(d) JSON body reuse: {failed:?}").into());
            }
            writeln!(log, "(d) JSON body reuse: identifier conflict")?;
            Ok(())
        },
    );
}

/// Pins each behaviour of the reused-routing-key fix that the regression test
/// above leaves open (found by the fix's independent verification, whose
/// mutants of these branches otherwise survived):
///
/// * a restart of a completed call with no later fragment is itself reported
///   as a conflict of that call, and the restart frame is attributed to it;
/// * a call the assembler cannot assemble (no `call_id`) on an ignored key
///   still fails typed through `unsupported`;
/// * a message text part on a key first seen as a non-text part fails typed;
/// * no selection ever turns a legitimate item's own repeated representations
///   into a conflict (an ignored item stays ignored when its kind is not
///   selected).
#[test]
fn reused_key_fix_paths_are_typed_and_selection_scoped() {
    run_logged(
        "reused_key_fix_paths_are_typed_and_selection_scoped",
        |log| {
            let now = Instant::now();
            let mut rng = SplitMix(0x2026_1002_0EED_0001);
            let event = |ty: &str, body: serde_json::Value| {
                let mut body = body;
                body["type"] = serde_json::Value::from(ty);
                format!("event: {ty}\ndata: {body}\n\n")
            };
            let call = |id: &str, args: &str, status: &str| {
                serde_json::json!({"id": id, "type": "function_call", "status": status,
                    "call_id": "call_a", "name": "shell", "arguments": args})
            };
            let args = "{\"command\":[\"ls\"]}";
            let created = event(
                "response.created",
                serde_json::json!({"response": {"id": "resp_k", "status": "in_progress",
                    "output": []}}),
            );
            let completed_event = event(
                "response.completed",
                serde_json::json!({"response": {"id": "resp_k", "status": "completed",
                    "output": []}}),
            );
            let full_call = event(
                "response.output_item.added",
                serde_json::json!({"output_index": 0, "item": call("fc_1", "", "in_progress")}),
            ) + &event(
                "response.function_call_arguments.delta",
                serde_json::json!({"item_id": "fc_1", "output_index": 0, "delta": args}),
            ) + &event(
                "response.output_item.done",
                serde_json::json!({"output_index": 0, "item": call("fc_1", args, "completed")}),
            );
            let reasoning = serde_json::json!({"id": "rs_1", "type": "reasoning", "summary": []});
            let reasoning_events = event(
                "response.output_item.added",
                serde_json::json!({"output_index": 0, "item": reasoning}),
            ) + &event(
                "response.output_item.done",
                serde_json::json!({"output_index": 0, "item": reasoning}),
            );

            // (a) A bare restart of a completed call: no fragment follows.
            let restart = event(
                "response.output_item.added",
                serde_json::json!({"output_index": 1, "item": call("fc_1", "", "in_progress")}),
            );
            let stream = created.clone() + &full_call + &restart + &completed_event;
            let (events, _) = assert_fragmentation_invariant(
                "(a) bare restart",
                WireFormat::OpenAiResponses,
                stream.as_bytes(),
                &mut rng,
                now,
            )?;
            let done = completed(&events);
            let restart_frame = frames(&events)
                .into_iter()
                .find(|f| f.raw.as_ref() == restart.as_bytes())
                .ok_or("(a) restart frame missing")?;
            let at_restart: Vec<ItemRef> = events
                .iter()
                .filter_map(|e| match e {
                    AssemblyEvent::RepresentationConflict { item, frame, .. }
                        if *frame == restart_frame.id =>
                    {
                        Some(*item)
                    }
                    _ => None,
                })
                .collect();
            if done.len() != 1
                || !failures(&events).is_empty()
                || at_restart != [done[0].item_ref]
                || !restart_frame.carries.iter().any(|c| c.item == done[0].item_ref)
            {
                return Err(format!(
                    "(a) bare restart: done {done:?}, conflicts at restart {at_restart:?}, \
                     carries {:?}",
                    restart_frame.carries
                )
                .into());
            }
            writeln!(
                log,
                "(a) bare restart: conflict and attribution at the restart"
            )?;

            // (b) A call without call_id (unsupported) reusing a reasoning id.
            let bare = serde_json::json!({"id": "rs_1", "type": "function_call",
                "status": "in_progress", "name": "shell", "arguments": ""});
            let added = event(
                "response.output_item.added",
                serde_json::json!({"output_index": 1, "item": bare}),
            );
            let stream = created.clone() + &reasoning_events + &added + &completed_event;
            let (events, _) = assert_fragmentation_invariant(
                "(b) unsupported reuse",
                WireFormat::OpenAiResponses,
                stream.as_bytes(),
                &mut rng,
                now,
            )?;
            let failed = failures(&events);
            let added_frame = frames(&events)
                .into_iter()
                .find(|f| f.raw.as_ref() == added.as_bytes())
                .ok_or("(b) frame missing")?;
            if failed.len() != 1
                || failed[0].identity.item_id.as_deref() != Some("rs_1")
                || !completed(&events).is_empty()
                || !added_frame.carries.iter().any(|c| c.item == failed[0].item)
            {
                return Err(format!("(b) unsupported reuse: {failed:?}").into());
            }
            writeln!(log, "(b) unsupported call on an ignored key: typed failure")?;

            // (c) A message text part on a key first seen as a non-text part.
            let message = |status: &str, content: serde_json::Value| {
                serde_json::json!({"id": "msg_1", "type": "message", "status": status,
                    "role": "assistant", "content": content})
            };
            let stream = created.clone()
                + &event(
                    "response.output_item.added",
                    serde_json::json!({"output_index": 0,
                        "item": message("in_progress", serde_json::json!([]))}),
                )
                + &event(
                    "response.content_part.added",
                    serde_json::json!({"item_id": "msg_1", "output_index": 0,
                        "content_index": 0, "part": {"type": "output_audio"}}),
                )
                + &event(
                    "response.output_item.done",
                    serde_json::json!({"output_index": 0, "item": message("completed",
                        serde_json::json!([{"type": "output_text", "text": "hi",
                            "annotations": []}]))}),
                )
                + &completed_event;
            let (events, _) = assert_fragmentation_invariant(
                "(c) text part reuse",
                WireFormat::OpenAiResponses,
                stream.as_bytes(),
                &mut rng,
                now,
            )?;
            let failed = failures(&events);
            if failed.len() != 1
                || !matches!(failed[0].kind, ItemFailureKind::IdentifierConflict { .. })
                || !completed(&events).is_empty()
            {
                return Err(format!("(c) text part on an ignored part key: {failed:?}").into());
            }
            writeln!(
                log,
                "(c) text part on an ignored part key: identifier conflict"
            )?;

            // (d) Selections: a non-selected item's repeated representations
            // stay ignored. Every SSE fixture, and a call with its
            // response.completed echo, under text-only and no selection.
            let echo = created.clone()
                + &full_call
                + &event(
                    "response.completed",
                    serde_json::json!({"response": {"id": "resp_k", "status": "completed",
                        "output": [reasoning, call("fc_1", args, "completed")]}}),
                );
            let mut inputs: Vec<(String, WireFormat, Vec<u8>)> = SSE_FIXTURES
                .iter()
                .map(|f| (f.name.to_owned(), f.format, f.text.as_bytes().to_vec()))
                .collect();
            inputs.push((
                "call with echo".to_owned(),
                WireFormat::OpenAiResponses,
                echo.into_bytes(),
            ));
            let text_only = ItemSelection {
                tool_calls: false,
                text: true,
            };
            let nothing = ItemSelection {
                tool_calls: false,
                text: false,
            };
            for selection in [text_only, nothing] {
                for (name, format, input) in &inputs {
                    let events = run(
                        *format,
                        selection,
                        AssemblyLimits::default(),
                        input,
                        &[],
                        now,
                    );
                    assert_lossless(&events, input)?;
                    assert_release_order(&events)?;
                    let tool_items =
                        completed(&events).iter().filter(|i| i.tool_call().is_some()).count();
                    let identifier_conflicts = failures(&events)
                        .into_iter()
                        .filter(|f| matches!(f.kind, ItemFailureKind::IdentifierConflict { .. }))
                        .count();
                    if identifier_conflicts != 0
                        || !conflicts(&events).is_empty()
                        || tool_items != 0
                    {
                        return Err(format!(
                            "(d) {name} under {selection:?}: {identifier_conflicts} identifier \
                             conflicts, {:?} representation conflicts, {tool_items} tool items",
                            conflicts(&events)
                        )
                        .into());
                    }
                }
            }
            writeln!(
                log,
                "(d) {} inputs under text-only and no selection: no conflict",
                inputs.len()
            )?;
            Ok(())
        },
    );
}
