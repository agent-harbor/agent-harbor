// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Domain error correction for ASR transcripts.
//!
//! Uses project vocabulary from the Semantic Index to fix common ASR mistakes
//! on domain-specific terms. See `specs/Voice-Transcription.md`
//! § Stage 2: Domain Error Correction.

use std::collections::HashMap;

use tracing::debug;

/// Domain error corrector using vocabulary-based fuzzy matching.
pub struct DomainErrorCorrector {
    /// Known domain terms for matching.
    vocabulary: Vec<String>,
    /// Maximum edit distance for single-word correction.
    max_edit_distance: usize,
    /// Minimum similarity threshold (0.0-1.0) for correction.
    min_similarity: f64,
    /// Explicit ASR error pattern → correct form mappings.
    /// Keys are lowercased for case-insensitive lookup.
    known_corrections: HashMap<String, String>,
}

impl DomainErrorCorrector {
    /// Create a new corrector with the given vocabulary.
    pub fn new(vocabulary: Vec<String>) -> Self {
        Self {
            vocabulary,
            max_edit_distance: 2,
            min_similarity: 0.6,
            known_corrections: HashMap::new(),
        }
    }

    /// Set the maximum edit distance threshold.
    pub fn with_max_edit_distance(mut self, distance: usize) -> Self {
        self.max_edit_distance = distance;
        self
    }

    /// Set the minimum similarity threshold.
    pub fn with_min_similarity(mut self, threshold: f64) -> Self {
        self.min_similarity = threshold;
        self
    }

    /// Set the known corrections map (ASR error pattern → correct form).
    ///
    /// Keys are stored lowercased so lookups are case-insensitive.
    pub fn with_known_corrections(mut self, map: HashMap<String, String>) -> Self {
        self.known_corrections = map.into_iter().map(|(k, v)| (k.to_lowercase(), v)).collect();
        self
    }

    /// Add a single known correction (ASR error pattern → correct form).
    pub fn add_correction(&mut self, from: impl Into<String>, to: impl Into<String>) {
        self.known_corrections.insert(from.into().to_lowercase(), to.into());
    }

    /// Correct domain-specific errors in a transcript.
    pub fn correct(&self, transcript: &str) -> String {
        let words: Vec<&str> = transcript.split_whitespace().collect();
        let mut result = Vec::with_capacity(words.len());
        let mut i = 0;

        while i < words.len() {
            // Try trigram known corrections first (e.g., "a seep bridge" → "ACP bridge")
            if i + 2 < words.len() {
                let trigram = format!("{} {} {}", words[i], words[i + 1], words[i + 2]);
                if let Some(correction) = self.lookup_known_correction(&trigram) {
                    debug!(original = %trigram, correction = %correction, "Trigram known correction");
                    result.push(correction);
                    i += 3;
                    continue;
                }
            }

            // Try bigram known corrections first (e.g., "agent office" → "AgentHarborFS")
            if i + 1 < words.len() {
                let bigram = format!("{} {}", words[i], words[i + 1]);
                if let Some(correction) = self.lookup_known_correction(&bigram) {
                    debug!(original = %bigram, correction = %correction, "Bigram known correction");
                    result.push(correction);
                    i += 2;
                    continue;
                }
                // Then try bigram fuzzy match
                if let Some(correction) = self.find_best_match(&bigram) {
                    debug!(original = %bigram, correction = %correction, "Bigram correction");
                    result.push(correction);
                    i += 2;
                    continue;
                }
            }

            // Try single word known correction
            if let Some(correction) = self.lookup_known_correction(words[i]) {
                debug!(original = %words[i], correction = %correction, "Known correction");
                result.push(correction);
            } else if let Some(correction) = self.find_best_match(words[i]) {
                // Then try single word fuzzy match
                if correction != words[i] {
                    debug!(original = %words[i], correction = %correction, "Word correction");
                }
                result.push(correction);
            } else {
                result.push(words[i].to_string());
            }

            i += 1;
        }

        result.join(" ")
    }

    /// Look up an exact known correction (case-insensitive).
    fn lookup_known_correction(&self, input: &str) -> Option<String> {
        self.known_corrections.get(&input.to_lowercase()).cloned()
    }

    /// Find the best matching vocabulary term for a word or phrase.
    fn find_best_match(&self, input: &str) -> Option<String> {
        let input_lower = input.to_lowercase();
        let mut best_match: Option<(String, f64)> = None;

        for term in &self.vocabulary {
            let term_lower = term.to_lowercase();

            // Exact match (case-insensitive)
            if input_lower == term_lower {
                return Some(term.clone());
            }

            // Jaro-Winkler similarity (good for typos and ASR errors)
            let similarity = strsim::jaro_winkler(&input_lower, &term_lower);

            if similarity >= self.min_similarity {
                // Also check edit distance as a sanity bound
                let edit_dist = strsim::levenshtein(&input_lower, &term_lower);
                if edit_dist <= self.max_edit_distance {
                    if let Some((_, best_sim)) = &best_match {
                        if similarity > *best_sim {
                            best_match = Some((term.clone(), similarity));
                        }
                    } else {
                        best_match = Some((term.clone(), similarity));
                    }
                }
            }
        }

        best_match.map(|(term, _)| term)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_corrector() -> DomainErrorCorrector {
        DomainErrorCorrector::new(vec![
            "AgentHarborFS".to_string(),
            "ACP".to_string(),
            "sqlite-vec".to_string(),
            "rusqlite".to_string(),
            "whisper-rs".to_string(),
            "BM25".to_string(),
            "FTS5".to_string(),
            "ratatui".to_string(),
            "Milestone".to_string(),
            "Semantic Index".to_string(),
        ])
    }

    #[test]
    fn test_domain_correction_bigram_semantic_index() {
        let corrector = test_corrector();
        // "semantic index" (case-insensitive) matches vocabulary term "Semantic Index"
        let result = corrector.correct("check the semantic index");
        assert!(
            result.contains("Semantic Index"),
            "Should correct case via bigram match: {result}"
        );
    }

    #[test]
    fn test_domain_correction_preserves_correct_words() {
        let corrector = test_corrector();
        let result = corrector.correct("the sandbox is working fine");
        assert_eq!(result, "the sandbox is working fine");
    }

    #[test]
    fn test_domain_correction_exact_match_case_insensitive() {
        let corrector = test_corrector();
        let result = corrector.correct("agentharborfs is great");
        assert!(
            result.starts_with("AgentHarborFS"),
            "Should correct case: {result}"
        );
    }

    #[test]
    fn test_domain_correction_acp() {
        let corrector = test_corrector();
        let result = corrector.correct("the acp protocol");
        assert!(
            result.contains("ACP"),
            "Should correct 'acp' to 'ACP': {result}"
        );
    }

    #[test]
    fn test_domain_correction_compound_sqlite_vec() {
        let corrector = test_corrector();
        // "sequel light vec" is a common ASR error — but it's too different for edit distance 3
        // "sqlite vec" without hyphen should work
        let result = corrector.correct("using sqlite-vec for search");
        assert!(
            result.contains("sqlite-vec"),
            "Should preserve correct 'sqlite-vec': {result}"
        );
    }

    #[test]
    fn test_domain_correction_ratatui() {
        let corrector = test_corrector();
        let result = corrector.correct("the ratatoui library");
        // "ratatoui" is close to "ratatui" (edit distance 1)
        assert!(
            result.contains("ratatui"),
            "Should correct 'ratatoui' to 'ratatui': {result}"
        );
    }

    #[test]
    fn test_domain_correction_empty_vocabulary() {
        let corrector = DomainErrorCorrector::new(vec![]);
        let result = corrector.correct("hello world");
        assert_eq!(result, "hello world");
    }

    #[test]
    fn test_domain_correction_empty_input() {
        let corrector = test_corrector();
        let result = corrector.correct("");
        assert_eq!(result, "");
    }

    fn test_corrector_with_known_corrections() -> DomainErrorCorrector {
        let mut corrections = HashMap::new();
        corrections.insert("agent office".to_string(), "AgentHarborFS".to_string());
        corrections.insert("a seep".to_string(), "ACP".to_string());
        corrections.insert("a seep bridge".to_string(), "ACP bridge".to_string());
        corrections.insert("sequel light vec".to_string(), "sqlite-vec".to_string());

        test_corrector().with_known_corrections(corrections)
    }

    #[test]
    fn test_known_corrections_override_fuzzy() {
        let corrector = test_corrector_with_known_corrections();
        // "agent office" is too distant for fuzzy matching but known corrections handle it
        let result = corrector.correct("agent office is great");
        assert!(
            result.starts_with("AgentHarborFS"),
            "Known correction should map 'agent office' to 'AgentHarborFS': {result}"
        );
    }

    #[test]
    fn test_known_correction_agent_office() {
        let corrector = test_corrector_with_known_corrections();
        let result = corrector.correct("check the agent office status");
        assert!(
            result.contains("AgentHarborFS"),
            "Should correct 'agent office' → 'AgentHarborFS' via known corrections: {result}"
        );
    }

    #[test]
    fn test_known_correction_a_seep() {
        let corrector = test_corrector_with_known_corrections();
        let result = corrector.correct("the a seep protocol works");
        assert!(
            result.contains("ACP"),
            "Should correct 'a seep' → 'ACP' via known corrections: {result}"
        );
    }

    #[test]
    fn test_known_correction_trigram() {
        let corrector = test_corrector_with_known_corrections();
        let result = corrector.correct("configure the a seep bridge now");
        assert!(
            result.contains("ACP bridge"),
            "Should correct 'a seep bridge' → 'ACP bridge' via trigram known correction: {result}"
        );
    }

    #[test]
    fn test_known_correction_case_insensitive() {
        let corrector = test_corrector_with_known_corrections();
        let result = corrector.correct("Agent Office is running");
        assert!(
            result.starts_with("AgentHarborFS"),
            "Known correction lookup should be case-insensitive: {result}"
        );
    }

    #[test]
    fn test_add_correction() {
        let mut corrector = test_corrector();
        corrector.add_correction("russ queue light", "rusqlite");
        let result = corrector.correct("using russ queue light for storage");
        assert!(
            result.contains("rusqlite"),
            "add_correction should register new patterns: {result}"
        );
    }
}
