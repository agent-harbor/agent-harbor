// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for model management (Inference-Node.md IN-AREQ2 and
//! IN-AREQ3).
//!
//! **Why a fixture HTTP source.** The model manager's contract is with any
//! HTTP origin that serves a file and honours `Range` (RFC 9110 §14). A real
//! Hugging Face download would make these tests depend on the network and on
//! gigabytes of transfer, and could not be made to drop a connection at a
//! chosen byte. So the source is a small axum server in this file, bound to
//! loopback, that serves byte strings, implements `Range` and `Content-Range`
//! as the RFC specifies, can cut a response short, and records the ranges it
//! was asked for. Everything else is real: the manager runs its production
//! code against the real filesystem, real `flock(2)` locks and real HTTP.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use ah_inference_node::catalog::{CATALOG_SCHEMA, Catalog};
use ah_inference_node::models::{ModelError, ModelManager, ModelState};
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use fs2::FileExt;
use sha2::{Digest, Sha256};

/// What the fixture serves and how it misbehaves.
#[derive(Default)]
struct Fixture {
    files: BTreeMap<String, Vec<u8>>,
    /// Cut the next N full-or-ranged responses after this many body bytes.
    cut_after: Option<(usize, u32)>,
    /// Answer every request with 200 and the whole file, ignoring `Range`.
    ignore_range: bool,
    /// Every `Range` header received, in order (None = no header).
    ranges: Vec<Option<String>>,
}

type Shared = Arc<Mutex<Fixture>>;

async fn serve_file(
    State(state): State<Shared>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let mut fx = state.lock().unwrap();
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).map(str::to_owned);
    fx.ranges.push(range.clone());
    let Some(data) = fx.files.get(&name).cloned() else {
        return Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap();
    };
    let start = match (&range, fx.ignore_range) {
        (Some(r), false) => r
            .strip_prefix("bytes=")
            .and_then(|r| r.strip_suffix('-'))
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0),
        _ => 0,
    };
    let body = data[start..].to_vec();
    let mut builder = Response::builder().header(header::CONTENT_LENGTH, body.len());
    builder = if start > 0 {
        builder.status(StatusCode::PARTIAL_CONTENT).header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{}", data.len() - 1, data.len()),
        )
    } else {
        builder.status(StatusCode::OK)
    };
    if let Some((after, remaining)) = fx.cut_after {
        if remaining > 0 {
            fx.cut_after = Some((after, remaining - 1));
            let head = body[..after.min(body.len())].to_vec();
            // Send the head, then fail the body: the connection drops with
            // fewer bytes than Content-Length promised.
            // The pause lets hyper flush the headers and the head first;
            // failing at once can abort the response before its headers.
            let stream = futures::stream::unfold(0u8, move |step| {
                let head = head.clone();
                async move {
                    match step {
                        0 => Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(head)), 1)),
                        1 => {
                            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                            Some((Err(std::io::Error::other("fixture cut the response")), 2))
                        }
                        _ => None,
                    }
                }
            });
            return builder.body(Body::from_stream(stream)).unwrap();
        }
    }
    builder.body(Body::from(body)).unwrap()
}

async fn start(fixture: Fixture) -> (SocketAddr, Shared) {
    let state: Shared = Arc::new(Mutex::new(fixture));
    let app = axum::Router::new()
        .route("/files/{name}", axum::routing::get(serve_file))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, state)
}

fn sha(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// A deterministic body of `n` bytes, distinct per `seed`.
fn bytes(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
}

/// A catalog whose models' files are served by the fixture at `addr`.
/// `models` is (id, [(file name, data, catalog sha256 override)]).
/// One test file: its name, its bytes, and an optional sha256 that replaces
/// the true digest in the catalog (to make a mismatch).
type TestFile<'a> = (&'a str, &'a [u8], Option<&'a str>);

fn catalog(addr: SocketAddr, models: &[(&str, Vec<TestFile<'_>>)]) -> Catalog {
    let mut text = format!("schema = \"{CATALOG_SCHEMA}\"\n");
    for (id, files) in models {
        text.push_str(&format!(
            "[[model]]\nid = \"{id}\"\ndescription = \"t\"\nengine = \"llama-cpp\"\ncapabilities = [\"llm\"]\nlicense = \"MIT\"\nrevision = \"r1\"\n"
        ));
        for (name, data, sha_override) in files {
            let digest = sha_override.map(str::to_owned).unwrap_or_else(|| sha(data));
            text.push_str(&format!(
                "[[model.file]]\npath = \"{name}\"\nurl = \"http://{addr}/files/{name}\"\nsize = {}\nsha256 = \"{digest}\"\n",
                data.len()
            ));
        }
    }
    Catalog::parse(&text).expect("test catalog")
}

fn no_progress(_: u64, _: u64) {}

#[tokio::test]
async fn a_pull_downloads_verifies_and_lists_the_model_as_verified() {
    let a = bytes(10_000, 1);
    let b = bytes(3_000, 2);
    let (addr, _) = start(Fixture {
        files: [("a.bin".into(), a.clone()), ("b.bin".into(), b.clone())].into(),
        ..Default::default()
    })
    .await;
    let cat = catalog(
        addr,
        &[("m", vec![("a.bin", &a, None), ("b.bin", &b, None)])],
    );
    let dir = tempfile::tempdir().unwrap();
    let mgr = ModelManager::new(dir.path(), None).unwrap();
    let entry = cat.get("m").unwrap();

    assert_eq!(mgr.state(entry).unwrap(), ModelState::Absent);
    mgr.pull(entry, &no_progress).await.unwrap();
    assert_eq!(mgr.state(entry).unwrap(), ModelState::Verified);
    assert_eq!(std::fs::read(dir.path().join("m/a.bin")).unwrap(), a);
    let listed = mgr.list(&cat, &BTreeSet::from(["m".to_string()])).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].bytes_present, 13_000);
    assert!(listed[0].enabled);
}

#[tokio::test]
async fn an_interrupted_download_resumes_from_where_it_stopped() {
    let data = bytes(50_000, 3);
    let (addr, state) = start(Fixture {
        files: [("big.bin".into(), data.clone())].into(),
        cut_after: Some((20_000, 1)),
        ..Default::default()
    })
    .await;
    let cat = catalog(addr, &[("m", vec![("big.bin", &data, None)])]);
    let dir = tempfile::tempdir().unwrap();
    let entry = cat.get("m").unwrap();

    // One attempt: the cut leaves a partial file and an Interrupted error.
    let once = ModelManager::new(dir.path(), None).unwrap().with_attempts(1);
    let err = once.pull(entry, &no_progress).await.unwrap_err();
    assert!(
        matches!(err, ModelError::Interrupted { have: 20_000, .. }),
        "{err}"
    );
    assert_eq!(
        std::fs::metadata(dir.path().join("m/big.bin.partial")).unwrap().len(),
        20_000
    );

    // The next pull asks only for the rest, and the digest covers the whole file.
    once.pull(entry, &no_progress).await.unwrap();
    assert_eq!(std::fs::read(dir.path().join("m/big.bin")).unwrap(), data);
    assert!(!dir.path().join("m/big.bin.partial").exists());
    let ranges = state.lock().unwrap().ranges.clone();
    assert_eq!(ranges, vec![None, Some("bytes=20000-".to_string())]);
}

#[tokio::test]
async fn a_source_that_ignores_range_restarts_the_file() {
    let data = bytes(30_000, 4);
    let (addr, state) = start(Fixture {
        files: [("f.bin".into(), data.clone())].into(),
        cut_after: Some((10_000, 1)),
        ignore_range: true,
        ..Default::default()
    })
    .await;
    let cat = catalog(addr, &[("m", vec![("f.bin", &data, None)])]);
    let dir = tempfile::tempdir().unwrap();
    let mgr = ModelManager::new(dir.path(), None).unwrap().with_attempts(2);
    mgr.pull(cat.get("m").unwrap(), &no_progress).await.unwrap();
    assert_eq!(std::fs::read(dir.path().join("m/f.bin")).unwrap(), data);
    assert_eq!(state.lock().unwrap().ranges.len(), 2);
}

#[tokio::test]
async fn a_wrong_digest_is_never_moved_into_place() {
    let data = bytes(5_000, 5);
    let (addr, _) = start(Fixture {
        files: [("f.bin".into(), data.clone())].into(),
        ..Default::default()
    })
    .await;
    let wrong = "ff".repeat(32);
    let cat = catalog(addr, &[("m", vec![("f.bin", &data, Some(&wrong))])]);
    let dir = tempfile::tempdir().unwrap();
    let mgr = ModelManager::new(dir.path(), None).unwrap();
    let entry = cat.get("m").unwrap();

    let err = mgr.pull(entry, &no_progress).await.unwrap_err();
    assert!(matches!(err, ModelError::DigestMismatch { .. }), "{err}");
    assert!(
        !dir.path().join("m/f.bin").exists(),
        "a mismatching file must not be moved into place"
    );
    assert!(
        !dir.path().join("m/f.bin.partial").exists(),
        "a mismatching partial is discarded"
    );
    assert_eq!(mgr.state(entry).unwrap(), ModelState::Absent);
}

#[tokio::test]
async fn one_corrupted_byte_takes_the_model_down_until_it_is_pulled_again() {
    // IN-AREQ2's "Observed by": corrupt one byte of a cached model; the
    // capability reports digest-mismatch and does not start.
    let data = bytes(8_000, 6);
    let (addr, _) = start(Fixture {
        files: [("w.gguf".into(), data.clone())].into(),
        ..Default::default()
    })
    .await;
    let cat = catalog(addr, &[("m", vec![("w.gguf", &data, None)])]);
    let dir = tempfile::tempdir().unwrap();
    let mgr = ModelManager::new(dir.path(), None).unwrap();
    let entry = cat.get("m").unwrap();
    mgr.pull(entry, &no_progress).await.unwrap();

    let path = dir.path().join("m/w.gguf");
    let mut corrupted = std::fs::read(&path).unwrap();
    corrupted[4_321] ^= 0x01;
    std::fs::write(&path, &corrupted).unwrap();

    // The size still matches, so only a full verification can see it, and
    // starting an engine (a lease with full verification) must refuse.
    let err = mgr.lease(entry, true).unwrap_err();
    assert!(matches!(err, ModelError::DigestMismatch { .. }), "{err}");
    assert_eq!(
        mgr.state(entry).unwrap(),
        ModelState::DigestMismatch {
            file: "w.gguf".into()
        }
    );
    // Even a lease without re-hashing refuses a model flagged as mismatching.
    assert!(matches!(
        mgr.lease(entry, false),
        Err(ModelError::NotReady { .. })
    ));

    // A pull replaces the bad file and clears the flag.
    mgr.pull(entry, &no_progress).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), data);
    assert_eq!(mgr.state(entry).unwrap(), ModelState::Verified);
    mgr.lease(entry, true).unwrap();
}

#[tokio::test]
async fn prune_never_removes_a_model_an_engine_holds() {
    let a = bytes(1_000, 7);
    let b = bytes(2_000, 8);
    let (addr, _) = start(Fixture {
        files: [("a.bin".into(), a.clone()), ("b.bin".into(), b.clone())].into(),
        ..Default::default()
    })
    .await;
    let cat = catalog(
        addr,
        &[
            ("held", vec![("a.bin", &a, None)]),
            ("idle", vec![("b.bin", &b, None)]),
        ],
    );
    let dir = tempfile::tempdir().unwrap();
    let mgr = ModelManager::new(dir.path(), None).unwrap();
    mgr.pull(cat.get("held").unwrap(), &no_progress).await.unwrap();
    mgr.pull(cat.get("idle").unwrap(), &no_progress).await.unwrap();
    // A directory no catalog model names is pruned too.
    std::fs::create_dir_all(dir.path().join("stale-model")).unwrap();

    let lease = mgr.lease(cat.get("held").unwrap(), false).unwrap();
    assert_eq!(
        mgr.state(cat.get("held").unwrap()).unwrap(),
        ModelState::InUse
    );

    // Nothing is enabled, so everything is a candidate; the held one stays.
    let dry = mgr.prune(&BTreeSet::new(), true).unwrap();
    assert_eq!(dry.busy, vec!["held".to_string()]);
    assert!(
        dir.path().join("idle").exists(),
        "a dry run removes nothing"
    );

    let report = mgr.prune(&BTreeSet::new(), false).unwrap();
    let removed: Vec<&str> = report.removed.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(removed, vec!["idle", "stale-model"]);
    assert!(
        report.removed[0].1 >= 2_000,
        "the reported size covers the files"
    );
    assert_eq!(report.busy, vec!["held".to_string()]);
    assert!(dir.path().join("held/a.bin").exists());
    assert!(!dir.path().join("idle").exists());

    drop(lease);
    let after = mgr.prune(&BTreeSet::new(), false).unwrap();
    assert_eq!(
        after.removed.len(),
        1,
        "once released, the model can be pruned"
    );
}

#[tokio::test]
async fn a_model_being_pulled_lists_as_downloading() {
    let data = bytes(1_000, 9);
    let (addr, _) = start(Fixture {
        files: [("f.bin".into(), data.clone())].into(),
        ..Default::default()
    })
    .await;
    let cat = catalog(addr, &[("m", vec![("f.bin", &data, None)])]);
    let dir = tempfile::tempdir().unwrap();
    let mgr = ModelManager::new(dir.path(), None).unwrap();
    let entry = cat.get("m").unwrap();

    // Stand in for another process mid-pull: its exclusive lock and partial file.
    std::fs::create_dir_all(dir.path().join("m")).unwrap();
    std::fs::write(dir.path().join("m/f.bin.partial"), &data[..300]).unwrap();
    let other = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.path().join("m/.lock"))
        .unwrap();
    other.lock_exclusive().unwrap();

    assert_eq!(mgr.state(entry).unwrap(), ModelState::Downloading);
    let err = mgr.pull(entry, &no_progress).await.unwrap_err();
    assert!(
        matches!(err, ModelError::Busy(_)),
        "a second pull must not race the first: {err}"
    );
    assert_eq!(
        mgr.list(&cat, &BTreeSet::new()).unwrap()[0].bytes_present,
        300
    );

    FileExt::unlock(&other).unwrap();
    assert_eq!(mgr.state(entry).unwrap(), ModelState::Absent);
    mgr.pull(entry, &no_progress).await.unwrap();
    assert_eq!(mgr.state(entry).unwrap(), ModelState::Verified);
}

#[tokio::test]
async fn a_mirror_serves_files_by_their_sha256() {
    let data = bytes(4_000, 10);
    let digest = sha(&data);
    // The mirror has the file only under its digest; the catalog URL 404s.
    let (addr, state) = start(Fixture {
        files: [(digest.clone(), data.clone())].into(),
        ..Default::default()
    })
    .await;
    let cat = catalog(addr, &[("m", vec![("f.bin", &data, None)])]);
    let dir = tempfile::tempdir().unwrap();
    let mirror = url::Url::parse(&format!("http://{addr}/files")).unwrap();
    let mgr = ModelManager::new(dir.path(), Some(mirror)).unwrap();
    mgr.pull(cat.get("m").unwrap(), &no_progress).await.unwrap();
    assert_eq!(std::fs::read(dir.path().join("m/f.bin")).unwrap(), data);
    assert_eq!(state.lock().unwrap().ranges.len(), 1);
}
