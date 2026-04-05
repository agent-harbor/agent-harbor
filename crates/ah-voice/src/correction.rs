// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Domain error correction for ASR transcripts.
//!
//! Uses project vocabulary from the Semantic Index to fix common ASR mistakes
//! on domain-specific terms. See `specs/Public/Voice-Channel.md`.

use tracing::debug;

/// Domain error corrector using vocabulary-based fuzzy matching.
pub struct DomainErrorCorrector {
    /// Known domain terms for matching.
    vocabulary: Vec<String>,
    /// Maximum edit distance for single-word correction.
    max_edit_distance: usize,
    /// Minimum similarity threshold (0.0-1.0) for correction.
    min_similarity: f64,
}

impl DomainErrorCorrector {
    /// Create a new corrector with the given vocabulary.
    pub fn new(vocabulary: Vec<String>) -> Self {
        Self {
            vocabulary,
            max_edit_distance: 2,
            min_similarity: 0.6,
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

    /// Correct domain-specific errors in a transcript.
    pub fn correct(&self, transcript: &str) -> String {
        let words: Vec<&str> = transcript.split_whitespace().collect();
        let mut result = Vec::with_capacity(words.len());
        let mut i = 0;

        while i < words.len() {
            // Try bigram correction first (e.g., "agent office" → "AgentFS")
            if i + 1 < words.len() {
                let bigram = format!("{} {}", words[i], words[i + 1]);
                if let Some(correction) = self.find_best_match(&bigram) {
                    debug!(original = %bigram, correction = %correction, "Bigram correction");
                    result.push(correction);
                    i += 2;
                    continue;
                }
            }

            // Try single word correction
            if let Some(correction) = self.find_best_match(words[i]) {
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
            "AgentFS".to_string(),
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
        let result = corrector.correct("agentfs is great");
        assert!(
            result.starts_with("AgentFS"),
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
}
