// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop ocr` — Linux OCR using Tesseract and visual-fallback path.
//!
//! When the accessibility tree yields insufficient text (e.g. canvas-rendered
//! content), this module captures a screenshot and runs Tesseract to extract
//! text with bounding boxes and confidence scores.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

#[cfg(target_os = "linux")]
use ah_process_output::ReliableOutput;
use anyhow::Result;
use clap::Args;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// CLI args
// ---------------------------------------------------------------------------

/// Run OCR on a screenshot of the desktop or a specific region.
#[derive(Args, Clone, Debug)]
pub struct OcrArgs {
    /// Target application name (informational).
    #[arg(long)]
    pub app: Option<String>,

    /// OCR region as "x1,y1,x2,y2" (pixel coordinates). If omitted, the
    /// full screen is captured.
    #[arg(long)]
    pub region: Option<String>,

    /// Existing desktop session ID or friendly name.
    #[arg(long)]
    pub session: Option<String>,

    /// Create a fresh desktop lifecycle session before running the command.
    #[arg(long = "new")]
    pub new_session: bool,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

// ---------------------------------------------------------------------------
// Data types
// ---------------------------------------------------------------------------

/// A single word/token recognised by Tesseract.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OcrWord {
    /// Recognised text.
    pub text: String,
    /// Tesseract confidence (0–100).
    pub confidence: f32,
    /// Bounding box: `[x, y, width, height]` in image pixels.
    pub bbox: [i32; 4],
    /// TSV `level` field (1=page, 2=block, 3=paragraph, 4=line, 5=word).
    pub level: i32,
    /// Line number within the block (from TSV `line_num` column).
    pub line_num: i32,
    /// Block number (from TSV `block_num` column).
    pub block_num: i32,
}

/// Full OCR result for one image.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrResult {
    /// Path to the screenshot that was analysed.
    pub screenshot_path: String,
    /// All recognised words with bounding boxes.
    pub words: Vec<OcrWord>,
    /// Concatenated recognised text (words joined by spaces, lines by newlines).
    pub full_text: String,
}

/// A single step in the visual-fallback execution trace.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FallbackTraceEntry {
    pub stage: String,
    pub status: FallbackStageStatus,
    pub detail: String,
}

/// Outcome of a fallback stage.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FallbackStageStatus {
    Success,
    Insufficient,
    Failed,
    Skipped,
}

/// Result of the visual-fallback pipeline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VisualFallbackResult {
    /// The text that was finally extracted.
    pub text: String,
    /// Which source provided the text (`"tree"` or `"ocr"`).
    pub source: String,
    /// Ordered list of stages attempted.
    pub trace: Vec<FallbackTraceEntry>,
}

// ---------------------------------------------------------------------------
// Tesseract TSV parsing
// ---------------------------------------------------------------------------

/// Parse Tesseract TSV output into a list of [`OcrWord`]s.
///
/// Tesseract TSV has a header row followed by data rows with columns:
/// `level  page_num  block_num  par_num  line_num  word_num  left  top  width  height  conf  text`
pub fn parse_tesseract_tsv(tsv: &str) -> Vec<OcrWord> {
    let mut words = Vec::new();
    for line in tsv.lines().skip(1) {
        // skip header
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 12 {
            continue;
        }
        let text = cols[11].trim();
        if text.is_empty() {
            continue;
        }
        let conf: f32 = cols[10].trim().parse().unwrap_or(-1.0);
        // Skip entries with negative confidence (Tesseract uses -1 for
        // structural rows that carry no recognised text).
        if conf < 0.0 {
            continue;
        }
        let level: i32 = cols[0].trim().parse().unwrap_or(0);
        let block_num: i32 = cols[2].trim().parse().unwrap_or(0);
        let line_num: i32 = cols[4].trim().parse().unwrap_or(0);
        let left: i32 = cols[6].trim().parse().unwrap_or(0);
        let top: i32 = cols[7].trim().parse().unwrap_or(0);
        let width: i32 = cols[8].trim().parse().unwrap_or(0);
        let height: i32 = cols[9].trim().parse().unwrap_or(0);
        words.push(OcrWord {
            text: text.to_string(),
            confidence: conf,
            bbox: [left, top, width, height],
            level,
            line_num,
            block_num,
        });
    }
    words
}

/// Reconstruct full text from OCR words, inserting newlines at line
/// boundaries (detected via `block_num` / `line_num` changes).
pub fn words_to_full_text(words: &[OcrWord]) -> String {
    let mut result = String::new();
    let mut prev_block: i32 = -1;
    let mut prev_line: i32 = -1;
    for w in words {
        if !result.is_empty() {
            if w.block_num != prev_block || w.line_num != prev_line {
                result.push('\n');
            } else {
                result.push(' ');
            }
        }
        result.push_str(&w.text);
        prev_block = w.block_num;
        prev_line = w.line_num;
    }
    result
}

// ---------------------------------------------------------------------------
// Region cropping helper
// ---------------------------------------------------------------------------

/// Build ffmpeg arguments to crop a region from an input image.
/// `region` is `"x1,y1,x2,y2"`.
pub fn ffmpeg_crop_args(
    input: &std::path::Path,
    output: &std::path::Path,
    region: &str,
) -> Result<Vec<String>> {
    let parts: Vec<&str> = region.split(',').collect();
    if parts.len() != 4 {
        anyhow::bail!("Expected region as 'x1,y1,x2,y2', got '{region}'");
    }
    let nums: Vec<i64> = parts
        .iter()
        .map(|p| p.trim().parse::<i64>())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| anyhow::anyhow!("Invalid region coordinate: {e}"))?;
    let (x1, y1, x2, y2) = (nums[0], nums[1], nums[2], nums[3]);
    let w = x2 - x1;
    let h = y2 - y1;
    if w <= 0 || h <= 0 {
        anyhow::bail!("Region has non-positive dimensions: {w}x{h}");
    }
    Ok(vec![
        "-y".into(),
        "-i".into(),
        input.display().to_string(),
        "-vf".into(),
        format!("crop={w}:{h}:{x1}:{y1}"),
        output.display().to_string(),
    ])
}

// ---------------------------------------------------------------------------
// Run Tesseract
// ---------------------------------------------------------------------------

/// Run Tesseract on `image_path` and return parsed OCR words.
#[cfg(target_os = "linux")]
fn run_tesseract(image_path: &std::path::Path) -> Result<Vec<OcrWord>> {
    if which::which("tesseract").is_err() {
        anyhow::bail!(
            "tesseract not found on PATH. \
             Install tesseract-ocr for OCR support."
        );
    }
    let output = std::process::Command::new("tesseract")
        .arg(image_path)
        .arg("stdout")
        .args(["--oem", "3", "--psm", "3", "tsv"])
        .reliable_output()
        .map_err(|e| anyhow::anyhow!("failed to run tesseract: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("tesseract exited with status {}: {stderr}", output.status);
    }
    let tsv = String::from_utf8_lossy(&output.stdout);
    Ok(parse_tesseract_tsv(&tsv))
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

impl OcrArgs {
    pub async fn run(self) -> Result<()> {
        // GuiAssert desktop substrate (GA3): an explicit selection routes this
        // verb through the binding and never falls back to the native path.
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate::run_ocr(&ga, &self).await;
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop OCR is only implemented for Linux");
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
        }
    }

    #[cfg(target_os = "linux")]
    async fn run_linux(&self) -> Result<()> {
        use super::capture;

        // 1. Take a screenshot.
        let screenshot_args = capture::ScreenshotArgs {
            app: self.app.clone(),
            region: None, // capture full screen first
            session: self.session.clone(),
            new_session: self.new_session,
            output: None,
            json: false,
        };
        let ts = chrono::Utc::now().format("%Y%m%dT%H%M%S");
        let screenshot_path = std::path::PathBuf::from(format!("ocr-screenshot-{ts}.png"));

        let target = super::session::resolve_or_create_target_session(
            self.session.as_deref(),
            self.new_session,
            super::session::DEFAULT_APPIUM_ENDPOINT,
        )
        .await?;
        if target.is_mock() {
            capture::write_mock_png(&screenshot_path)?;
        } else {
            let capture_env = capture::DesktopCaptureEnv::for_target(&target)?;
            screenshot_args.capture_with_available_backend(&screenshot_path, &capture_env)?;
        }

        // 2. Optionally crop to the requested region.
        let ocr_input = if let Some(ref region) = self.region {
            let cropped = screenshot_path.with_extension("cropped.png");
            let args = ffmpeg_crop_args(&screenshot_path, &cropped, region)?;
            let status = std::process::Command::new("ffmpeg")
                .args(&args)
                .status()
                .map_err(|e| anyhow::anyhow!("failed to run ffmpeg for cropping: {e}"))?;
            if !status.success() {
                anyhow::bail!("ffmpeg crop exited with status {status}");
            }
            // Clean up the full screenshot.
            let _ = std::fs::remove_file(&screenshot_path);
            cropped
        } else {
            screenshot_path
        };

        // 3. Run Tesseract.
        let words = run_tesseract(&ocr_input)?;
        let full_text = words_to_full_text(&words);

        let result = OcrResult {
            screenshot_path: ocr_input.display().to_string(),
            words: words.clone(),
            full_text: full_text.clone(),
        };

        // 4. Output.
        if self.json {
            println!("{}", serde_json::to_string_pretty(&result)?);
        } else {
            if !full_text.is_empty() {
                println!("{full_text}");
            } else {
                println!("(no text recognised)");
            }
            println!(
                "\n[OCR: {} word(s) from {}]",
                words.len(),
                ocr_input.display()
            );
        }

        // Clean up temporary screenshot.
        let _ = std::fs::remove_file(&ocr_input);

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Visual fallback
// ---------------------------------------------------------------------------

/// Orchestrates the visual-fallback pipeline: try the accessibility tree
/// first; if text is empty or insufficient, fall back to screenshot + OCR.
pub struct VisualFallback {
    /// Minimum number of non-whitespace characters the tree must return
    /// before we consider it "sufficient".
    pub min_tree_chars: usize,
    /// Optional region to OCR (if the tree attempt provides bounding-box
    /// context).
    pub region: Option<String>,
}

impl Default for VisualFallback {
    fn default() -> Self {
        Self {
            min_tree_chars: 1,
            region: None,
        }
    }
}

impl VisualFallback {
    pub fn new() -> Self {
        Self::default()
    }

    /// Run the fallback pipeline with an already-extracted tree text.
    ///
    /// This is a pure-logic function that does not call Appium or Tesseract
    /// itself, making it testable without external processes.  The caller
    /// supplies:
    ///
    /// * `tree_text` — the text obtained from the accessibility tree (may be
    ///   empty or `None` if the tree query itself failed).
    /// * `ocr_fn` — a callback that captures a screenshot, runs OCR, and
    ///   returns the recognised text (or an error).
    pub fn run_with<F>(&self, tree_text: Option<&str>, ocr_fn: F) -> VisualFallbackResult
    where
        F: FnOnce() -> Result<String>,
    {
        let mut trace = Vec::new();

        // Stage 1: accessibility tree.
        match tree_text {
            Some(text) if text.trim().len() >= self.min_tree_chars => {
                trace.push(FallbackTraceEntry {
                    stage: "tree".into(),
                    status: FallbackStageStatus::Success,
                    detail: format!("{} chars extracted", text.len()),
                });
                return VisualFallbackResult {
                    text: text.to_string(),
                    source: "tree".into(),
                    trace,
                };
            }
            Some(text) => {
                trace.push(FallbackTraceEntry {
                    stage: "tree".into(),
                    status: FallbackStageStatus::Insufficient,
                    detail: format!(
                        "only {} chars (need >= {})",
                        text.trim().len(),
                        self.min_tree_chars
                    ),
                });
            }
            None => {
                trace.push(FallbackTraceEntry {
                    stage: "tree".into(),
                    status: FallbackStageStatus::Failed,
                    detail: "tree query returned no result".into(),
                });
            }
        }

        // Stage 2: screenshot + OCR.
        trace.push(FallbackTraceEntry {
            stage: "screenshot".into(),
            status: FallbackStageStatus::Success,
            detail: "capturing screenshot for OCR".into(),
        });

        match ocr_fn() {
            Ok(text) if !text.trim().is_empty() => {
                trace.push(FallbackTraceEntry {
                    stage: "ocr".into(),
                    status: FallbackStageStatus::Success,
                    detail: format!("{} chars recognised", text.len()),
                });
                VisualFallbackResult {
                    text,
                    source: "ocr".into(),
                    trace,
                }
            }
            Ok(_) => {
                trace.push(FallbackTraceEntry {
                    stage: "ocr".into(),
                    status: FallbackStageStatus::Insufficient,
                    detail: "OCR returned empty text".into(),
                });
                VisualFallbackResult {
                    text: String::new(),
                    source: "ocr".into(),
                    trace,
                }
            }
            Err(e) => {
                trace.push(FallbackTraceEntry {
                    stage: "ocr".into(),
                    status: FallbackStageStatus::Failed,
                    detail: format!("OCR failed: {e}"),
                });
                VisualFallbackResult {
                    text: String::new(),
                    source: "ocr".into(),
                    trace,
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -- Tesseract TSV parsing tests ----------------------------------------

    const SAMPLE_TSV: &str = "\
level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext
1\t1\t0\t0\t0\t0\t0\t0\t1920\t1080\t-1\t
2\t1\t1\t0\t0\t0\t100\t200\t400\t50\t-1\t
3\t1\t1\t1\t0\t0\t100\t200\t400\t50\t-1\t
4\t1\t1\t1\t1\t0\t100\t200\t400\t25\t-1\t
5\t1\t1\t1\t1\t1\t100\t200\t80\t25\t95.5\tHello
5\t1\t1\t1\t1\t2\t190\t200\t90\t25\t92.3\tWorld
4\t1\t1\t1\t2\t0\t100\t230\t400\t25\t-1\t
5\t1\t1\t1\t2\t1\t100\t230\t120\t25\t88.1\tFoo
5\t1\t1\t1\t2\t2\t230\t230\t60\t25\t91.0\tBar";

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_tesseract_tsv_word_count() {
        let words = parse_tesseract_tsv(SAMPLE_TSV);
        assert_eq!(words.len(), 4);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_tesseract_tsv_fields() {
        let words = parse_tesseract_tsv(SAMPLE_TSV);
        let hello = &words[0];
        assert_eq!(hello.text, "Hello");
        assert!((hello.confidence - 95.5).abs() < 0.01);
        assert_eq!(hello.bbox, [100, 200, 80, 25]);
        assert_eq!(hello.level, 5);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_tesseract_tsv_skips_negative_conf() {
        let words = parse_tesseract_tsv(SAMPLE_TSV);
        assert!(words.iter().all(|w| w.confidence >= 0.0));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_tesseract_tsv_empty() {
        let words = parse_tesseract_tsv(
            "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n",
        );
        assert!(words.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_tesseract_tsv_malformed() {
        let words = parse_tesseract_tsv("this\tis\tnot\tvalid");
        assert!(words.is_empty());
    }

    // -- words_to_full_text tests -------------------------------------------

    #[test]
    #[serial_test::parallel(env)]
    fn test_words_to_full_text() {
        let words = parse_tesseract_tsv(SAMPLE_TSV);
        let text = words_to_full_text(&words);
        assert_eq!(text, "Hello World\nFoo Bar");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_words_to_full_text_empty() {
        let text = words_to_full_text(&[]);
        assert!(text.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_words_to_full_text_single_word() {
        let words = vec![OcrWord {
            text: "Single".into(),
            confidence: 90.0,
            bbox: [0, 0, 100, 20],
            level: 5,
            line_num: 1,
            block_num: 1,
        }];
        assert_eq!(words_to_full_text(&words), "Single");
    }

    // -- ffmpeg_crop_args tests ---------------------------------------------

    #[test]
    #[serial_test::parallel(env)]
    fn test_ffmpeg_crop_args_valid() {
        let args = ffmpeg_crop_args(
            std::path::Path::new("/tmp/input.png"),
            std::path::Path::new("/tmp/output.png"),
            "100,200,500,600",
        )
        .unwrap();
        assert!(args.contains(&"crop=400:400:100:200".to_string()));
        assert!(args.contains(&"/tmp/input.png".to_string()));
        assert!(args.contains(&"/tmp/output.png".to_string()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_ffmpeg_crop_args_invalid_region() {
        assert!(
            ffmpeg_crop_args(
                std::path::Path::new("a.png"),
                std::path::Path::new("b.png"),
                "100,200",
            )
            .is_err()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_ffmpeg_crop_args_non_positive() {
        assert!(
            ffmpeg_crop_args(
                std::path::Path::new("a.png"),
                std::path::Path::new("b.png"),
                "500,500,100,100",
            )
            .is_err()
        );
    }

    // -- VisualFallback tests -----------------------------------------------

    #[test]
    #[serial_test::parallel(env)]
    fn test_fallback_tree_sufficient() {
        let fb = VisualFallback::new();
        let result = fb.run_with(Some("Hello World"), || Ok("OCR text".into()));
        assert_eq!(result.source, "tree");
        assert_eq!(result.text, "Hello World");
        assert_eq!(result.trace.len(), 1);
        assert_eq!(result.trace[0].stage, "tree");
        assert_eq!(result.trace[0].status, FallbackStageStatus::Success);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_fallback_tree_insufficient_falls_to_ocr() {
        let fb = VisualFallback {
            min_tree_chars: 20,
            region: None,
        };
        let result = fb.run_with(Some("Hi"), || Ok("OCR extracted text".into()));
        assert_eq!(result.source, "ocr");
        assert_eq!(result.text, "OCR extracted text");
        assert_eq!(result.trace.len(), 3); // tree + screenshot + ocr
        assert_eq!(result.trace[0].stage, "tree");
        assert_eq!(result.trace[0].status, FallbackStageStatus::Insufficient);
        assert_eq!(result.trace[1].stage, "screenshot");
        assert_eq!(result.trace[2].stage, "ocr");
        assert_eq!(result.trace[2].status, FallbackStageStatus::Success);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_fallback_tree_none_falls_to_ocr() {
        let fb = VisualFallback::new();
        let result = fb.run_with(None, || Ok("fallback text".into()));
        assert_eq!(result.source, "ocr");
        assert_eq!(result.text, "fallback text");
        assert_eq!(result.trace[0].stage, "tree");
        assert_eq!(result.trace[0].status, FallbackStageStatus::Failed);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_fallback_tree_empty_falls_to_ocr() {
        let fb = VisualFallback::new();
        let result = fb.run_with(Some(""), || Ok("ocr result".into()));
        assert_eq!(result.source, "ocr");
        assert_eq!(result.trace[0].status, FallbackStageStatus::Insufficient);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_fallback_ocr_fails() {
        let fb = VisualFallback::new();
        let result = fb.run_with(None, || Err(anyhow::anyhow!("tesseract not found")));
        assert!(result.text.is_empty());
        assert_eq!(
            result.trace.last().unwrap().status,
            FallbackStageStatus::Failed
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_fallback_ocr_empty() {
        let fb = VisualFallback::new();
        let result = fb.run_with(None, || Ok("  ".into()));
        assert_eq!(
            result.trace.last().unwrap().status,
            FallbackStageStatus::Insufficient
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_fallback_trace_order_tree_then_ocr() {
        let fb = VisualFallback::new();
        let result = fb.run_with(None, || Ok("text".into()));
        let stages: Vec<&str> = result.trace.iter().map(|t| t.stage.as_str()).collect();
        assert_eq!(stages, vec!["tree", "screenshot", "ocr"]);
    }
}
