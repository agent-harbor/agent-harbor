// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS2 engine benchmark: plain SQLite against SQLCipher on a history corpus.
//!
//! Builds a deterministic synthetic corpus of conversations (10,000 by
//! default), stores it in the schema SDS3 plans for `history.sqlite` (turns
//! plus two external-content FTS5 indexes, `unicode61` for words and
//! `trigram` for substrings), and measures:
//!
//! - **insert**: wall time to insert the corpus in transactions of 100
//!   conversations, WAL mode, `synchronous = FULL` (the daemon's policy);
//! - **FTS query**: per-query latency of `bm25()`-ranked word queries and
//!   trigram substring queries (`LIMIT 20`), median and 95th percentile;
//! - **open**: open + `PRAGMA key` + first schema read, median of repeated
//!   opens (warm OS page cache), with a raw key and, for comparison, with a
//!   passphrase (SQLCipher's default 256,000-iteration PBKDF2).
//!
//! The engine is fixed at build time (see this crate's `Cargo.toml`): a plain
//! build measures the `unkeyed` mode only; a `--features sqlcipher` build
//! measures `unkeyed` and `keyed`. The corpus is invented text from a
//! generated vocabulary; nothing here reads real data, and the benchmark key
//! is a fixed constant used only for these throwaway files.
//!
//! Usage: `ah-sqlite-engine-bench [--conversations N] [--queries N]
//! [--opens N] [--dir PATH]`. Prints one Markdown table row per mode.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{Connection, params};

/// Turns per conversation; bodies are 30–80 words.
const TURNS_PER_CONVERSATION: usize = 6;
/// Conversations per write transaction.
const BATCH: usize = 100;
/// Distinct generated words; picks are skewed towards the front, like text.
const VOCABULARY: usize = 5_000;
/// Benchmark-only raw key (not a secret: it protects throwaway files).
const BENCH_KEY: [u8; 32] = [0x5C; 32];

/// SplitMix64: a tiny deterministic generator, so every run and every engine
/// sees exactly the same corpus and queries. <https://prng.di.unimi.it/splitmix64.c>
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    /// A skewed index: small indexes are much more frequent (squared uniform).
    fn skewed(&mut self, bound: usize) -> usize {
        let unit = (self.next() >> 11) as f64 / (1u64 << 53) as f64;
        ((unit * unit) * bound as f64) as usize
    }
}

fn vocabulary() -> Vec<String> {
    const SYLLABLES: [&str; 24] = [
        "ka", "lo", "mi", "ren", "sa", "tor", "vel", "qu", "zan", "dri", "po", "lum", "ex", "an",
        "ter", "is", "ob", "ul", "fen", "gra", "hal", "ne", "op", "wy",
    ];
    let mut rng = Rng(0xA11CE);
    (0..VOCABULARY)
        .map(|_| {
            let count = 2 + rng.below(3);
            (0..count).map(|_| SYLLABLES[rng.below(SYLLABLES.len())]).collect()
        })
        .collect()
}

fn sentence(rng: &mut Rng, words: &[String], count: usize) -> String {
    (0..count)
        .map(|_| words[rng.skewed(words.len())].as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Keying {
    Unkeyed,
    RawKey,
    Passphrase,
}

impl Keying {
    fn label(self) -> &'static str {
        match self {
            Keying::Unkeyed => "unkeyed",
            Keying::RawKey => "keyed (raw key)",
            Keying::Passphrase => "keyed (passphrase)",
        }
    }
}

/// Run a pragma and drain whatever rows it answers with (`PRAGMA key` answers
/// "ok" on SQLCipher 4, `PRAGMA journal_mode` the new mode); rusqlite's
/// `execute` refuses statements that return rows.
fn pragma(connection: &Connection, sql: &str) -> rusqlite::Result<()> {
    let mut statement = connection.prepare(sql)?;
    let mut rows = statement.query([])?;
    while rows.next()?.is_some() {}
    Ok(())
}

fn open(path: &Path, keying: Keying) -> rusqlite::Result<Connection> {
    let connection = Connection::open(path)?;
    match keying {
        Keying::Unkeyed => {}
        Keying::RawKey => pragma(
            &connection,
            &format!("PRAGMA key = \"x'{}'\"", hex::encode(BENCH_KEY)),
        )?,
        Keying::Passphrase => pragma(&connection, "PRAGMA key = 'bench-only passphrase'")?,
    }
    connection.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
        row.get::<_, i64>(0)
    })?;
    Ok(connection)
}

fn create_schema(connection: &Connection) -> rusqlite::Result<()> {
    pragma(connection, "PRAGMA journal_mode = WAL")?;
    pragma(connection, "PRAGMA synchronous = FULL")?;
    connection.execute_batch(
        "         CREATE TABLE conversations(id INTEGER PRIMARY KEY, title TEXT NOT NULL, created_at INTEGER NOT NULL);
         CREATE TABLE turns(id INTEGER PRIMARY KEY, conversation_id INTEGER NOT NULL REFERENCES conversations(id),
                            idx INTEGER NOT NULL, role TEXT NOT NULL, title TEXT NOT NULL, body TEXT NOT NULL);
         CREATE VIRTUAL TABLE history_words USING fts5(title, body, content = 'turns', content_rowid = 'id',
                                                       tokenize = 'unicode61');
         CREATE VIRTUAL TABLE history_trigram USING fts5(title, body, content = 'turns', content_rowid = 'id',
                                                         tokenize = 'trigram');",
    )
}

/// Insert the corpus; returns the elapsed wall time.
fn insert_corpus(
    connection: &mut Connection,
    words: &[String],
    conversations: usize,
) -> rusqlite::Result<Duration> {
    let mut rng = Rng(0xC0FFEE);
    let started = Instant::now();
    let mut turn_id = 0_i64;
    for batch_start in (0..conversations).step_by(BATCH) {
        let transaction = connection.transaction()?;
        {
            let mut conversation = transaction.prepare_cached(
                "INSERT INTO conversations(id, title, created_at) VALUES (?1, ?2, ?3)",
            )?;
            let mut turn = transaction.prepare_cached(
                "INSERT INTO turns(id, conversation_id, idx, role, title, body) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut words_index = transaction.prepare_cached(
                "INSERT INTO history_words(rowid, title, body) VALUES (?1, ?2, ?3)",
            )?;
            let mut trigram_index = transaction.prepare_cached(
                "INSERT INTO history_trigram(rowid, title, body) VALUES (?1, ?2, ?3)",
            )?;
            for id in batch_start..(batch_start + BATCH).min(conversations) {
                let title_words = 3 + rng.below(4);
                let title = sentence(&mut rng, words, title_words);
                conversation.execute(params![id as i64, title, 1_700_000_000 + id as i64])?;
                for idx in 0..TURNS_PER_CONVERSATION {
                    turn_id += 1;
                    let role = if idx % 2 == 0 { "user" } else { "assistant" };
                    let turn_title = if idx == 0 { title.as_str() } else { "" };
                    let body_words = 30 + rng.below(51);
                    let body = sentence(&mut rng, words, body_words);
                    turn.execute(params![
                        turn_id, id as i64, idx as i64, role, turn_title, body
                    ])?;
                    words_index.execute(params![turn_id, turn_title, body])?;
                    trigram_index.execute(params![turn_id, turn_title, body])?;
                }
            }
        }
        transaction.commit()?;
    }
    let elapsed = started.elapsed();
    connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    Ok(elapsed)
}

fn percentile(samples: &mut [Duration], fraction: f64) -> Duration {
    samples.sort_unstable();
    let index = ((samples.len() - 1) as f64 * fraction).round() as usize;
    samples[index]
}

struct QueryTimes {
    word_p50: Duration,
    word_p95: Duration,
    substring_p50: Duration,
    substring_p95: Duration,
}

fn time_queries(
    connection: &Connection,
    words: &[String],
    queries: usize,
) -> rusqlite::Result<QueryTimes> {
    let mut rng = Rng(0xFEED);
    let mut word_times = Vec::with_capacity(queries);
    let mut substring_times = Vec::with_capacity(queries);
    let mut word_query = connection.prepare(
        "SELECT rowid FROM history_words WHERE history_words MATCH ?1 ORDER BY bm25(history_words, 10.0, 1.0) LIMIT 20",
    )?;
    let mut substring_query = connection.prepare(
        "SELECT rowid FROM history_trigram WHERE history_trigram MATCH ?1 ORDER BY bm25(history_trigram, 10.0, 1.0) LIMIT 20",
    )?;
    let mut hits = 0_usize;
    for _ in 0..queries {
        // Mid-frequency words: neither the stop-word-like head nor absent ones.
        let word = &words[200 + rng.below(2_000)];
        let started = Instant::now();
        hits += word_query.query_map([word], |row| row.get::<_, i64>(0))?.count();
        word_times.push(started.elapsed());

        let source = &words[200 + rng.below(2_000)];
        let other = &words[200 + rng.below(2_000)];
        // A substring that spans a word boundary, like a pasted fragment.
        let fragment = format!(
            "{} {}",
            &source[source.len().saturating_sub(3)..],
            &other[..other.len().min(3)]
        );
        let started = Instant::now();
        hits += substring_query
            .query_map([format!("\"{fragment}\"")], |row| row.get::<_, i64>(0))?
            .count();
        substring_times.push(started.elapsed());
    }
    assert!(hits > 0, "the benchmark queries must match something");
    Ok(QueryTimes {
        word_p50: percentile(&mut word_times, 0.5),
        word_p95: percentile(&mut word_times, 0.95),
        substring_p50: percentile(&mut substring_times, 0.5),
        substring_p95: percentile(&mut substring_times, 0.95),
    })
}

fn median_open(path: &Path, keying: Keying, opens: usize) -> rusqlite::Result<Duration> {
    let mut times = Vec::with_capacity(opens);
    for _ in 0..opens {
        let started = Instant::now();
        let connection = open(path, keying)?;
        times.push(started.elapsed());
        drop(connection);
    }
    Ok(percentile(&mut times, 0.5))
}

fn remove_database(path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

fn engine_label() -> rusqlite::Result<String> {
    let connection = Connection::open_in_memory()?;
    let version: String = connection.query_row("SELECT sqlite_version()", [], |row| row.get(0))?;
    let cipher: Option<String> =
        connection.query_row("PRAGMA cipher_version", [], |row| row.get(0)).ok();
    Ok(match cipher {
        Some(cipher) => format!("SQLCipher {cipher} (SQLite {version})"),
        None => format!("SQLite {version}"),
    })
}

fn millis(duration: Duration) -> String {
    format!("{:.3}", duration.as_secs_f64() * 1_000.0)
}

struct Args {
    conversations: usize,
    queries: usize,
    opens: usize,
    dir: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        conversations: 10_000,
        queries: 200,
        opens: 50,
        dir: None,
    };
    let mut iter = std::env::args().skip(1);
    while let Some(flag) = iter.next() {
        let mut value = || iter.next().ok_or_else(|| format!("{flag} needs a value"));
        let number =
            |text: String| text.parse::<usize>().map_err(|error| format!("{flag}: {error}"));
        match flag.as_str() {
            "--conversations" => args.conversations = number(value()?)?,
            "--queries" => args.queries = number(value()?)?,
            "--opens" => args.opens = number(value()?)?,
            "--dir" => args.dir = Some(PathBuf::from(value()?)),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if args.conversations == 0 || args.queries == 0 || args.opens == 0 {
        return Err("counts must be positive".into());
    }
    Ok(args)
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    // The table is this tool's output (not logging), written to stdout.
    let mut out = std::io::stdout().lock();
    let args = parse_args()?;
    let dir = match &args.dir {
        Some(dir) => dir.clone(),
        None => std::env::temp_dir().join(format!("ah-sqlite-engine-bench-{}", std::process::id())),
    };
    std::fs::create_dir_all(&dir)?;
    let engine = engine_label()?;
    let words = vocabulary();
    let modes: &[Keying] = if cfg!(feature = "sqlcipher") {
        &[Keying::Unkeyed, Keying::RawKey]
    } else {
        &[Keying::Unkeyed]
    };

    writeln!(
        out,
        "| engine | mode | conversations | insert total (s) | insert per conversation (ms) | word query p50 / p95 (ms) | substring query p50 / p95 (ms) | open p50 (ms) | file size (MiB) |"
    )?;
    writeln!(out, "|---|---|---|---|---|---|---|---|---|")?;
    for &keying in modes {
        let path = dir.join(format!(
            "bench-{}.sqlite",
            if keying == Keying::Unkeyed {
                "unkeyed"
            } else {
                "keyed"
            }
        ));
        remove_database(&path);
        let mut connection = open(&path, keying)?;
        create_schema(&connection)?;
        let insert = insert_corpus(&mut connection, &words, args.conversations)?;
        let queries = time_queries(&connection, &words, args.queries)?;
        drop(connection);
        let size = std::fs::metadata(&path)?.len();
        let open_time = median_open(&path, keying, args.opens)?;
        writeln!(
            out,
            "| {engine} | {} | {} | {:.2} | {} | {} / {} | {} / {} | {} | {:.1} |",
            keying.label(),
            args.conversations,
            insert.as_secs_f64(),
            millis(insert / args.conversations as u32),
            millis(queries.word_p50),
            millis(queries.word_p95),
            millis(queries.substring_p50),
            millis(queries.substring_p95),
            millis(open_time),
            size as f64 / (1024.0 * 1024.0),
        )?;
        remove_database(&path);
    }
    if cfg!(feature = "sqlcipher") {
        // Open cost of a passphrase key (PBKDF2) on a small database, for the
        // raw-key decision; the corpus size does not affect it.
        let path = dir.join("bench-passphrase.sqlite");
        remove_database(&path);
        open(&path, Keying::Passphrase)?.execute_batch("CREATE TABLE probe(x INTEGER);")?;
        let open_time = median_open(&path, Keying::Passphrase, args.opens.min(10))?;
        writeln!(
            out,
            "| {engine} | {} | - | - | - | - | - | {} | - |",
            Keying::Passphrase.label(),
            millis(open_time)
        )?;
        remove_database(&path);
    }
    if args.dir.is_none() {
        let _ = std::fs::remove_dir(&dir);
    }
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        let _ = writeln!(std::io::stderr(), "ah-sqlite-engine-bench: {error}");
        std::process::exit(1);
    }
}
