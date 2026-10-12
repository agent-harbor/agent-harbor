// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Turning a wake name ("Harbor", "Agent Harbor") into the token strings the
//! sherpa-onnx keyword spotters expect in their keywords buffer.
//!
//! - The gigaspeech KWS model uses a SentencePiece **unigram** vocabulary
//!   (`bpe.model` is a protobuf despite the name). A word is segmented with
//!   Viterbi over the piece log-probabilities: `HARBOR` -> `▁HA R B OR`.
//! - The zh-en KWS model uses ARPAbet phones with stress (`en.phone` is a
//!   CMUdict-style lexicon): `HARBOR` -> `HH AA1 R B ER0`. A name that is not
//!   in the lexicon cannot be spotted until it is given a pronunciation (the
//!   product would need a G2P model or a user-editable pronunciation).

use std::collections::HashMap;

fn varint(b: &[u8], i: &mut usize) -> u64 {
    let mut v = 0u64;
    let mut s = 0;
    loop {
        let x = b[*i];
        *i += 1;
        v |= ((x & 0x7f) as u64) << s;
        if x < 0x80 {
            return v;
        }
        s += 7;
    }
}

/// Reads the `pieces` (field 1: piece string + score) out of a SentencePiece
/// ModelProto without a protobuf dependency.
pub fn load_sentencepiece(path: &str) -> Result<HashMap<String, f32>, String> {
    let b = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let mut out = HashMap::new();
    let mut i = 0;
    while i < b.len() {
        let key = varint(&b, &mut i);
        let (field, wt) = (key >> 3, key & 7);
        match wt {
            0 => {
                varint(&b, &mut i);
            }
            1 => i += 8,
            5 => i += 4,
            2 => {
                let len = varint(&b, &mut i) as usize;
                let msg = &b[i..i + len];
                if field == 1 {
                    let (mut piece, mut score, mut j) = (String::new(), 0f32, 0);
                    while j < msg.len() {
                        let k = varint(msg, &mut j);
                        match (k >> 3, k & 7) {
                            (1, 2) => {
                                let l = varint(msg, &mut j) as usize;
                                piece = String::from_utf8_lossy(&msg[j..j + l]).into();
                                j += l;
                            }
                            (2, 5) => {
                                score = f32::from_le_bytes(msg[j..j + 4].try_into().unwrap());
                                j += 4;
                            }
                            (_, 0) => {
                                varint(msg, &mut j);
                            }
                            (_, 2) => {
                                let l = varint(msg, &mut j) as usize;
                                j += l;
                            }
                            (_, 5) => j += 4,
                            (_, 1) => j += 8,
                            _ => break,
                        }
                    }
                    out.insert(piece, score);
                }
                i += len;
            }
            _ => break,
        }
    }
    Ok(out)
}

/// SentencePiece unigram segmentation (Viterbi). Words are upper-cased because
/// the gigaspeech vocabulary is upper-case.
pub fn unigram_encode(pieces: &HashMap<String, f32>, text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in text.split_whitespace() {
        let w: Vec<char> = std::iter::once('\u{2581}').chain(word.to_uppercase().chars()).collect();
        let n = w.len();
        let mut best: Vec<(f32, usize)> = vec![(f32::NEG_INFINITY, 0); n + 1];
        best[0].0 = 0.0;
        for end in 1..=n {
            for start in 0..end {
                let piece: String = w[start..end].iter().collect();
                // A single unknown char gets a large penalty so a path always exists.
                let score = pieces.get(&piece).copied().or(if end - start == 1 {
                    Some(-100.0)
                } else {
                    None
                });
                if let Some(sc) = score {
                    let cand = best[start].0 + sc;
                    if cand > best[end].0 {
                        best[end] = (cand, start);
                    }
                }
            }
        }
        let mut seg = Vec::new();
        let mut end = n;
        while end > 0 {
            let start = best[end].1;
            seg.push(w[start..end].iter().collect::<String>());
            end = start;
        }
        seg.reverse();
        out.extend(seg);
    }
    out
}

/// CMUdict-style lexicon: `WORD PH1 PH2 ...`, possibly several lines per word.
pub fn load_lexicon(path: &str) -> Result<HashMap<String, Vec<String>>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        if let Some(w) = it.next() {
            let pron = it.collect::<Vec<_>>().join(" ");
            if !pron.is_empty() {
                out.entry(w.to_uppercase()).or_default().push(pron);
            }
        }
    }
    Ok(out)
}

/// All pronunciations of a (possibly multi-word) name, as the cartesian
/// product of each word's lexicon entries (capped).
pub fn lexicon_encode(
    lex: &HashMap<String, Vec<String>>,
    text: &str,
) -> Result<Vec<String>, String> {
    let mut acc = vec![String::new()];
    for word in text.split_whitespace() {
        let w = word.to_uppercase();
        let prons = lex
            .get(&w)
            .ok_or_else(|| format!("'{w}' is not in the phone lexicon (en.phone)"))?;
        let mut next = Vec::new();
        for a in &acc {
            for p in prons {
                next.push(if a.is_empty() {
                    p.clone()
                } else {
                    format!("{a} {p}")
                });
            }
        }
        next.truncate(8);
        acc = next;
    }
    acc.dedup();
    Ok(acc)
}
