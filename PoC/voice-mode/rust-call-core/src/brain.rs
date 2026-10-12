// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The responder side of the call: talks to the shared brain
//! (`PoC/voice-mode/brain`), plus a tiny fake brain for repeatable tests.

use crate::backends::{Timings, with_current};
use ah_voice::{VoiceCallAgentReply, VoiceCallResponder, VoiceCallTurnInput, VoiceError};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrainApi {
    /// `POST /chat/completions` with `"stream": true` (first-token time is
    /// measured; the full text is still handed to the core in one piece).
    ChatStream,
    /// `POST /messages`, Anthropic shape, non-streaming — what the REST
    /// server's `LlmVoiceCallResponder` speaks.
    Messages,
}

pub struct BrainResponder {
    pub client: reqwest::Client,
    pub base_url: String,
    pub api: BrainApi,
    pub timings: Timings,
    pub captions: bool,
    /// Wake name to strip if the first transcript still starts with it.
    pub strip_leading: Option<String>,
    pub goodbye: String,
}

/// Whisper's non-speech outputs ("[BLANK_AUDIO]", "(wind blowing)", "...").
fn is_noise_transcript(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return true;
    }
    let mut depth = 0i32;
    let mut stripped = String::new();
    for c in t.chars() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = (depth - 1).max(0),
            _ if depth == 0 => stripped.push(c),
            _ => {}
        }
    }
    !stripped.chars().any(|c| c.is_alphanumeric())
}

/// Drop a leading "<name>" / "hey <name>" from the first transcript, allowing
/// Whisper's spelling variants ("Harbour", "Harper") within edit distance 2.
pub fn strip_name(text: &str, name: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let norm =
        |w: &str| w.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    let name_words: Vec<String> = name.split_whitespace().map(norm).collect();
    for skip in 0..=1 {
        if skip == 1
            && !matches!(
                words.first().map(|w| norm(w)).as_deref(),
                Some("hey" | "hi" | "ok" | "okay")
            )
        {
            break;
        }
        let candidate = &words[skip.min(words.len())..];
        if candidate.len() < name_words.len() {
            break;
        }
        let matched = name_words.iter().zip(candidate).all(|(n, w)| {
            let w = norm(w);
            levenshtein(n, &w) <= if n.len() >= 5 { 2 } else { 1 }
        });
        if matched {
            return candidate[name_words.len()..].join(" ");
        }
    }
    text.to_string()
}

fn levenshtein(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            cur[j + 1] = (prev[j] + (ca != *cb) as usize).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

#[async_trait]
impl VoiceCallResponder for BrainResponder {
    async fn respond(&mut self, turn: VoiceCallTurnInput) -> ah_voice::Result<VoiceCallAgentReply> {
        let mut text = turn.command_text.trim().to_string();
        if turn.turn_index == 1 {
            if let Some(name) = &self.strip_leading {
                text = strip_name(&text, name);
            }
        }
        if is_noise_transcript(&text) {
            if self.captions {
                println!("\x1b[2m(ignored non-speech turn)\x1b[0m");
            }
            return Ok(VoiceCallAgentReply::continuing(""));
        }
        if turn.user_requested_end {
            // End phrase: answer locally, don't spend a brain turn on it.
            with_current(&self.timings, |t| {
                t.brain_done_at = Some(Instant::now());
                t.reply = self.goodbye.clone();
            });
            if self.captions {
                println!("\x1b[1;35mharbor:\x1b[0m {}", self.goodbye);
            }
            return Ok(VoiceCallAgentReply::ending(self.goodbye.clone()));
        }
        with_current(&self.timings, |t| t.brain_called = true);
        let reply = match self.api {
            BrainApi::Messages => self.messages(&text).await,
            BrainApi::ChatStream => self.chat_stream(&text).await,
        }
        .map_err(|e| VoiceError::Transcription(format!("brain request failed: {e}")))?;
        with_current(&self.timings, |t| {
            t.brain_done_at = Some(Instant::now());
            t.reply = reply.clone();
        });
        Ok(VoiceCallAgentReply::continuing(reply))
    }
}

impl BrainResponder {
    async fn messages(&self, text: &str) -> anyhow::Result<String> {
        let response: Value = self
            .client
            .post(format!("{}/messages", self.base_url.trim_end_matches('/')))
            .json(&json!({
                "model": "brain",
                "max_tokens": 512,
                "messages": [{"role": "user", "content": text}],
            }))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let reply = response["content"][0]["text"].as_str().unwrap_or_default().trim().to_string();
        with_current(&self.timings, |t| {
            t.brain_first_token_at = Some(Instant::now())
        });
        if self.captions {
            println!("\x1b[1;35mharbor:\x1b[0m {reply}");
        }
        Ok(reply)
    }

    async fn chat_stream(&self, text: &str) -> anyhow::Result<String> {
        use std::io::Write;
        let mut response = self
            .client
            .post(format!(
                "{}/chat/completions",
                self.base_url.trim_end_matches('/')
            ))
            .json(&json!({
                "model": "brain",
                "stream": true,
                "messages": [{"role": "user", "content": text}],
            }))
            .send()
            .await?
            .error_for_status()?;
        let mut buf = String::new();
        let mut reply = String::new();
        let mut first = true;
        if self.captions {
            print!("\x1b[1;35mharbor:\x1b[0m ");
        }
        'outer: while let Some(chunk) = response.chunk().await? {
            buf.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(pos) = buf.find('\n') {
                let line = buf[..pos].trim().to_string();
                buf.drain(..=pos);
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim();
                if data == "[DONE]" {
                    break 'outer;
                }
                let Ok(v) = serde_json::from_str::<Value>(data) else {
                    continue;
                };
                if let Some(delta) = v["choices"][0]["delta"]["content"].as_str() {
                    if delta.is_empty() {
                        continue;
                    }
                    if first {
                        first = false;
                        with_current(&self.timings, |t| {
                            t.brain_first_token_at = Some(Instant::now())
                        });
                    }
                    reply.push_str(delta);
                    if self.captions {
                        print!("{delta}");
                        let _ = std::io::stdout().flush();
                    }
                }
            }
        }
        if self.captions {
            println!();
        }
        Ok(reply.trim().to_string())
    }
}

// --------------------------------------------------------------- fake brain ---

/// Minimal brain stand-in: answers both endpoints after a fixed delay with a
/// canned sentence that echoes the question. HTTP/1.1, one request per
/// connection, good enough for reqwest.
pub async fn run_fake_brain(port: u16, first_token_ms: u64, total_ms: u64) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    eprintln!(
        "fake brain on http://127.0.0.1:{port}/v1 (first token {first_token_ms} ms, full reply {total_ms} ms)"
    );
    loop {
        let (mut sock, _) = listener.accept().await?;
        tokio::spawn(async move {
            let mut req = Vec::new();
            let mut tmp = [0u8; 8192];
            // Read headers, then Content-Length bytes of body.
            let (header_end, content_len) = loop {
                let n = match sock.read(&mut tmp).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n,
                };
                req.extend_from_slice(&tmp[..n]);
                if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&req[..pos]).to_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| {
                            l.strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    break (pos + 4, len);
                }
            };
            while req.len() < header_end + content_len {
                let n = match sock.read(&mut tmp).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n,
                };
                req.extend_from_slice(&tmp[..n]);
            }
            let head = String::from_utf8_lossy(&req[..header_end]).to_string();
            let body: Value = serde_json::from_slice(&req[header_end..]).unwrap_or(Value::Null);
            let question = body["messages"]
                .as_array()
                .and_then(|m| m.last())
                .and_then(|m| m["content"].as_str())
                .unwrap_or("")
                .to_string();
            let answer = format!(
                "You said: {}. This is the fake brain answering in two short sentences so you can hear the voice.",
                question.trim_end_matches(['.', '?', '!'])
            );
            tokio::time::sleep(Duration::from_millis(first_token_ms)).await;
            if head.contains("/chat/completions") {
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n")
                    .await;
                let words: Vec<&str> = answer.split_inclusive(' ').collect();
                let per_word = total_ms.saturating_sub(first_token_ms) / words.len().max(1) as u64;
                for w in words {
                    let ev = json!({"object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":w}}]});
                    if sock.write_all(format!("data: {ev}\n\n").as_bytes()).await.is_err() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(per_word)).await;
                }
                let _ = sock.write_all(b"data: [DONE]\n\n").await;
            } else {
                tokio::time::sleep(Duration::from_millis(
                    total_ms.saturating_sub(first_token_ms),
                ))
                .await;
                let payload = json!({"type":"message","role":"assistant","content":[{"type":"text","text":answer}]}).to_string();
                let _ = sock
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                            payload.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            }
            let _ = sock.shutdown().await;
        });
    }
}
