// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live, non-skipping BuildKit regression for the dependency-first Layer-3
//! cache boundary. Invoke only through the dedicated Just target.

use ah_process_output::ReliableOutput;
use std::{
    any::Any,
    fs::{self, File, OpenOptions},
    io::{BufReader, Read, Write},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};

use ah_vm_recipe::{DockerBuildOptions, Recipe, build_devcontainer_image};
use anyhow::{Context, Result, bail, ensure};

const BASE_IMAGE: &str = "mcr.microsoft.com/devcontainers/base:ubuntu";
const HOST_GIT_SECRET: &[u8] = b"m68-host-git-state-must-not-enter-image";
const UNTRACKED_SECRET: &[u8] = b"m68-untracked-secret-must-not-enter-image";

const RECIPE: &str = r#"
[recipe]
name = "m68-live-cache"
description = "M68 dependency-first BuildKit cache regression"
output_image_pattern = "m68-live-cache"

[base]
kind = "devcontainer"
image = "mcr.microsoft.com/devcontainers/base:ubuntu"
family = "linux-ubuntu-24.04"

[[stage]]
name = "dependency-warmup"
script = "scripts/warmup.sh"
user = "root"
cache_key_inputs = ["deps.lock"]

[[stage.share]]
host = "."
tag = "workspace"
mode = "ro"

[[stage]]
name = "finalize-checkout"
script = "scripts/finalize.sh"
user = "root"

[[stage.share]]
host = "."
tag = "workspace"
mode = "ro"

[layer3_source]
strategy = "dependency-first"
share = "workspace"
destination = "/workspace/project"
warmup_through = "dependency-warmup"

[output]
tags = ["latest"]
"#;

struct Resources {
    root: PathBuf,
    images: Vec<String>,
}

impl Resources {
    fn cleanup(self, log: &mut File) -> Result<()> {
        let mut failures = Vec::new();
        for image in self.images.iter().rev() {
            let inspect = match logged_output(log, "docker", &["image", "inspect", image]) {
                Ok(output) => output,
                Err(error) => {
                    failures.push(format!("inspect image {image} before cleanup: {error:#}"));
                    continue;
                }
            };
            if !inspect.status.success() {
                let stderr = String::from_utf8_lossy(&inspect.stderr);
                if stderr.contains("No such image") || stderr.contains("No such object") {
                    continue;
                }
                failures.push(format!(
                    "inspect image {image} before cleanup failed: {}",
                    stderr.trim()
                ));
                continue;
            }
            if let Err(error) = run_logged(log, "docker", &["image", "rm", "--force", image]) {
                failures.push(format!("remove image {image}: {error:#}"));
                continue;
            }
            let inspect = logged_output(log, "docker", &["image", "inspect", image]);
            match inspect {
                Ok(output) if !output.status.success() => {}
                Ok(output) => failures.push(format!(
                    "removed image {image} remains inspectable: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )),
                Err(error) => failures.push(format!("inspect removed image {image}: {error:#}")),
            }
        }
        match fs::remove_dir_all(&self.root) {
            Ok(()) if !self.root.exists() => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(()) => failures.push(format!(
                "remove fixture/context/carrier root {} left it present",
                self.root.display()
            )),
            Err(error) => failures.push(format!(
                "remove fixture/context/carrier root {}: {error}",
                self.root.display()
            )),
        }
        if failures.is_empty() {
            Ok(())
        } else {
            bail!(failures.join("; "));
        }
    }
}

#[test]
fn dependency_first_buildkit_cache_reuses_warmup_and_freezes_checkout() {
    let log_path = new_log_path();
    let mut log =
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .unwrap_or_else(|error| {
                panic!(
                    "create live Docker test log {}: {error}",
                    log_path.display()
                )
            });
    let root = unique_work_root();
    let fixture = root.join("fixture");
    let mut resources = Resources {
        root: root.clone(),
        images: Vec::new(),
    };

    let result = catch_unwind(AssertUnwindSafe(|| -> Result<()> {
        ensure!(
            std::env::var("DOCKER_BUILDKIT").as_deref() == Ok("1"),
            "DOCKER_BUILDKIT=1 is required; run just test-vm-recipe-live-docker"
        );
        fs::create_dir_all(&fixture)
            .with_context(|| format!("create live fixture root {}", fixture.display()))?;

        // The base must already be available. Pulling here would turn a cache
        // regression into a network-dependent test and hide an unsuitable base.
        run_logged(&mut log, "docker", &["image", "inspect", BASE_IMAGE])?;
        run_logged(
            &mut log,
            "docker",
            &[
                "run",
                "--rm",
                "--entrypoint",
                "git",
                BASE_IMAGE,
                "--version",
            ],
        )?;
        run_logged(&mut log, "docker", &["info"])?;

        write_fixture(&mut log, &fixture)?;
        let recipe = Recipe::from_str(RECIPE).context("parse live dependency-first recipe")?;
        let nonce = unique_suffix();
        let image_a = format!("ah-m68-dependency-first-{nonce}:a");
        let image_b = format!("ah-m68-dependency-first-{nonce}:b");
        resources.images.push(image_a.clone());
        resources.images.push(image_b.clone());

        log_marker(&mut log, "BUILD A START")?;
        let outcome_a = build_devcontainer_image(
            &recipe,
            &fixture,
            &image_a,
            &DockerBuildOptions {
                build_context_dir: Some(root.join("context-a")),
                build_log_path: Some(log_path.clone()),
                ..Default::default()
            },
        )
        .context("build image A through ah-vm-recipe production API")?;
        ensure!(
            !outcome_a.build_skipped,
            "image A was not materialized: {}",
            outcome_a.build_stderr
        );
        ensure!(
            outcome_a.build_stderr.is_empty(),
            "image A returned build stderr"
        );
        log_marker(&mut log, "BUILD A END")?;
        assert_context_is_bounded(&outcome_a.build_context)?;
        ensure!(
            image_text(&mut log, &image_a, "cat /workspace/project/source.txt")? == "source-A\n",
            "image A does not retain its original checkout"
        );
        let marker_a = image_text(
            &mut log,
            &image_a,
            "od -An -v -tx1 /opt/m68-warmup-marker | tr -d ' \\n'",
        )?;
        ensure!(
            marker_a.len() == 64,
            "image A warmup marker is not 32 bytes"
        );

        fs::write(fixture.join("source.txt"), b"source-B\n")
            .context("make an ordinary tracked source edit without staging it")?;
        ensure!(
            git(&mut log, &fixture, &["diff", "--name-only"])? == "source.txt\n",
            "image B fixture must carry exactly one unstaged tracked source edit; untracked secret remains intentionally present"
        );
        ensure!(
            git(&mut log, &fixture, &["diff", "--cached", "--name-only"])?.is_empty(),
            "image B fixture must not stage the ordinary tracked source edit"
        );

        log_marker(&mut log, "BUILD B START")?;
        let outcome_b = build_devcontainer_image(
            &recipe,
            &fixture,
            &image_b,
            &DockerBuildOptions {
                build_context_dir: Some(root.join("context-b")),
                build_log_path: Some(log_path.clone()),
                ..Default::default()
            },
        )
        .context("build image B through ah-vm-recipe production API")?;
        ensure!(
            !outcome_b.build_skipped,
            "image B was not materialized: {}",
            outcome_b.build_stderr
        );
        ensure!(
            outcome_b.build_stderr.is_empty(),
            "image B returned build stderr"
        );
        log_marker(&mut log, "BUILD B END")?;
        assert_context_is_bounded(&outcome_b.build_context)?;

        let marker_b = image_text(
            &mut log,
            &image_b,
            "od -An -v -tx1 /opt/m68-warmup-marker | tr -d ' \\n'",
        )?;
        ensure!(
            marker_a == marker_b,
            "dependency warmup was rebuilt instead of reused: marker A={marker_a}, marker B={marker_b}"
        );
        ensure!(
            image_text(&mut log, &image_b, "cat /workspace/project/source.txt")? == "source-B\n",
            "image B does not contain the changed tracked source"
        );
        ensure!(
            image_text(&mut log, &image_a, "cat /workspace/project/source.txt")? == "source-A\n",
            "image A was mutated after image B was built"
        );
        ensure!(
            image_text(&mut log, &image_b, "git diff -- source.txt")?.contains("+source-B"),
            "image B did not retain the tracked dirty patch"
        );

        for image in [&image_a, &image_b] {
            run_logged(
                &mut log,
                "docker",
                &[
                    "run",
                    "--rm",
                    "--entrypoint",
                    "/bin/sh",
                    image,
                    "-eu",
                    "-c",
                    "test ! -e /workspace/project/untracked-secret; ! grep -R -F -q 'm68-host-git-state-must-not-enter-image' /workspace/project/.git",
                ],
            )?;
            assert_image_archive_excludes(
                &mut log,
                &root,
                image,
                &[HOST_GIT_SECRET, UNTRACKED_SECRET],
            )?;
        }

        ensure!(
            !outcome_a.dockerfile.contains("_ah_shares/workspace")
                && !outcome_b.dockerfile.contains("_ah_shares/workspace"),
            "dependency-first OCI lowering copied a complete project share before warmup"
        );
        assert_build_output_markers_retained(&mut log, &log_path)?;
        Ok(())
    }))
    .unwrap_or_else(|payload| {
        Err(anyhow::anyhow!(
            "test panicked: {}",
            panic_payload_message(payload.as_ref())
        ))
    });

    let cleanup = resources.cleanup(&mut log);
    let outcome = match (result, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(primary), Ok(())) => Err(primary),
        (Ok(()), Err(cleanup)) => Err(cleanup),
        (Err(primary), Err(cleanup)) => {
            Err(anyhow::anyhow!("{primary:#}; cleanup failure: {cleanup:#}"))
        }
    };
    if let Err(error) = outcome {
        writeln!(log, "failure={error:#}").ok();
        log.flush().ok();
        let bytes = fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
        panic!(
            "{error:#}; full live Docker test log: {} ({bytes} bytes)",
            log_path.display()
        );
    }
    writeln!(log, "result=passed").expect("write live Docker test result");
    log.flush().expect("flush live Docker test log");
}

fn panic_payload_message(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload")
}

fn write_fixture(log: &mut File, root: &Path) -> Result<()> {
    fs::create_dir_all(root.join("scripts"))?;
    fs::write(root.join("deps.lock"), b"dependency-v1\n")?;
    fs::write(root.join("source.txt"), b"source-A\n")?;
    fs::write(root.join("untracked-secret"), UNTRACKED_SECRET)?;
    fs::write(
        root.join("scripts/warmup.sh"),
        b"#!/bin/sh\nset -eu\ndd if=/dev/urandom of=/opt/m68-warmup-marker bs=32 count=1 status=none\n",
    )?;
    fs::write(
        root.join("scripts/finalize.sh"),
        b"#!/bin/sh\nset -eu\ntest -f /opt/m68-warmup-marker\ntest -f /workspace/project/source.txt\ntest -d /workspace/project/.git\ntest ! -e /workspace/project/untracked-secret\n",
    )?;
    git(log, root, &["init", "--quiet", "--initial-branch=main"])?;
    git(log, root, &["config", "user.name", "M68 Docker Live Test"])?;
    git(
        log,
        root,
        &["config", "user.email", "m68-live@example.invalid"],
    )?;
    git(
        log,
        root,
        &[
            "config",
            "m68.host-state",
            "m68-host-git-state-must-not-enter-image",
        ],
    )?;
    fs::write(root.join(".git/info/m68-host-state"), HOST_GIT_SECRET)?;
    git(log, root, &["add", "deps.lock", "source.txt", "scripts"])?;
    git(log, root, &["commit", "--quiet", "-m", "fixture"])?;
    Ok(())
}

fn log_marker(log: &mut File, marker: &str) -> Result<()> {
    writeln!(log, "=== {marker} ===")?;
    log.flush()?;
    Ok(())
}

fn assert_build_output_markers_retained(log: &mut File, log_path: &Path) -> Result<()> {
    log.flush()?;
    let contents = fs::read_to_string(log_path)
        .with_context(|| format!("read full live Docker log {}", log_path.display()))?;
    for (start, end) in [
        ("=== BUILD A START ===", "=== BUILD A END ==="),
        ("=== BUILD B START ===", "=== BUILD B END ==="),
    ] {
        let start_at = contents
            .find(start)
            .ok_or_else(|| anyhow::anyhow!("live Docker log is missing {start}"))?;
        let end_at = contents[start_at..]
            .find(end)
            .map(|offset| start_at + offset)
            .ok_or_else(|| anyhow::anyhow!("live Docker log is missing {end}"))?;
        ensure!(
            contents[start_at..end_at].contains("#"),
            "live Docker log retained no BuildKit output between {start} and {end}"
        );
    }
    Ok(())
}

fn assert_context_is_bounded(context: &Path) -> Result<()> {
    ensure!(
        context.join("_ah_dependencies/workspace/deps.lock").is_file(),
        "dependency context omitted its declared lockfile"
    );
    ensure!(
        !context.join("_ah_dependencies/workspace/source.txt").exists(),
        "ordinary source crossed the dependency warmup boundary"
    );
    ensure!(
        !context.join("_ah_dependencies/workspace/untracked-secret").exists(),
        "untracked secret entered the dependency context"
    );
    ensure!(
        !context.join("_ah_shares/workspace").exists(),
        "legacy full workspace share entered the dependency-first context"
    );
    assert_tree_excludes(context, HOST_GIT_SECRET)?;
    assert_tree_excludes(context, UNTRACKED_SECRET)?;
    Ok(())
}

fn assert_image_archive_excludes(
    log: &mut File,
    root: &Path,
    image: &str,
    needles: &[&[u8]],
) -> Result<()> {
    let archive = root.join(format!("{}.tar", image.replace([':', '/'], "_")));
    run_logged(
        log,
        "docker",
        &[
            "image",
            "save",
            "--output",
            archive.to_str().context("archive path is UTF-8")?,
            image,
        ],
    )?;
    let scan = (|| -> Result<()> {
        let size = fs::metadata(&archive)
            .with_context(|| format!("stat image archive {}", archive.display()))?
            .len();
        writeln!(log, "archive={} bytes={size}", archive.display())?;
        log.flush()?;
        if let Some(needle) = archive_contains_any(&archive, needles)? {
            bail!(
                "image {image} contains forbidden host-only bytes: {}",
                String::from_utf8_lossy(needle)
            );
        }
        Ok(())
    })();
    let remove = fs::remove_file(&archive)
        .with_context(|| format!("remove image archive {}", archive.display()));
    match (scan, remove) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(scan), Ok(())) => Err(scan),
        (Ok(()), Err(remove)) => Err(remove),
        (Err(scan), Err(remove)) => Err(anyhow::anyhow!(
            "{scan:#}; archive cleanup failure: {remove:#}"
        )),
    }
}

fn archive_contains_any<'a>(archive: &Path, needles: &[&'a [u8]]) -> Result<Option<&'a [u8]>> {
    ensure!(
        needles.iter().all(|needle| !needle.is_empty()),
        "archive scan needles must not be empty"
    );
    let mut reader = BufReader::new(
        File::open(archive).with_context(|| format!("open image archive {}", archive.display()))?,
    );
    let mut buffer = [0_u8; 64 * 1024];
    let prefixes = needles.iter().map(|needle| kmp_prefix_table(needle)).collect::<Vec<_>>();
    let mut matched = vec![0_usize; needles.len()];
    loop {
        let bytes_read = reader
            .read(&mut buffer)
            .with_context(|| format!("read image archive {}", archive.display()))?;
        if bytes_read == 0 {
            return Ok(None);
        }
        for byte in &buffer[..bytes_read] {
            for (index, needle) in needles.iter().copied().enumerate() {
                while matched[index] > 0 && needle[matched[index]] != *byte {
                    matched[index] = prefixes[index][matched[index] - 1];
                }
                if needle[matched[index]] == *byte {
                    matched[index] += 1;
                    if matched[index] == needle.len() {
                        return Ok(Some(needle));
                    }
                }
            }
        }
    }
}

fn kmp_prefix_table(needle: &[u8]) -> Vec<usize> {
    let mut prefixes = vec![0; needle.len()];
    let mut matched = 0;
    for index in 1..needle.len() {
        while matched > 0 && needle[matched] != needle[index] {
            matched = prefixes[matched - 1];
        }
        if needle[matched] == needle[index] {
            matched += 1;
        }
        prefixes[index] = matched;
    }
    prefixes
}

fn assert_tree_excludes(root: &Path, needle: &[u8]) -> Result<()> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                pending.push(entry.path());
            } else if file_type.is_file() {
                let bytes = fs::read(entry.path())?;
                ensure!(
                    !bytes.windows(needle.len()).any(|window| window == needle),
                    "forbidden host-only bytes entered {}",
                    entry.path().display()
                );
            }
        }
    }
    Ok(())
}

fn image_text(log: &mut File, image: &str, script: &str) -> Result<String> {
    let output = run_logged(
        log,
        "docker",
        &[
            "run",
            "--rm",
            "--entrypoint",
            "/bin/sh",
            image,
            "-eu",
            "-c",
            script,
        ],
    )?;
    String::from_utf8(output.stdout).context("image command stdout is UTF-8")
}

fn git(log: &mut File, root: &Path, args: &[&str]) -> Result<String> {
    let mut command = vec!["-C", root.to_str().context("fixture path is UTF-8")?];
    command.extend_from_slice(args);
    let output = run_logged(log, "git", &command)?;
    String::from_utf8(output.stdout).context("git stdout is UTF-8")
}

fn run_logged(log: &mut File, program: &str, args: &[&str]) -> Result<Output> {
    let output = logged_output(log, program, args)?;
    if output.status.success() {
        Ok(output)
    } else {
        bail!(
            "{program} {:?} failed with {}; stderr: {}",
            args,
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
}

fn logged_output(log: &mut File, program: &str, args: &[&str]) -> Result<Output> {
    writeln!(log, "$ {program} {}", args.join(" "))?;
    log.flush()?;
    let output = Command::new(program)
        .args(args)
        .reliable_output()
        .with_context(|| format!("spawn {program} {:?}", args))?;
    writeln!(log, "status={}", output.status)?;
    log.write_all(b"stdout:\n")?;
    log.write_all(&output.stdout)?;
    if !output.stdout.ends_with(b"\n") {
        log.write_all(b"\n")?;
    }
    log.write_all(b"stderr:\n")?;
    log.write_all(&output.stderr)?;
    if !output.stderr.ends_with(b"\n") {
        log.write_all(b"\n")?;
    }
    log.flush()?;
    Ok(output)
}

fn unique_suffix() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_nanos()
    )
}

fn unique_work_root() -> PathBuf {
    let root = std::env::temp_dir().join(format!("ah-m68-live-docker-{}", unique_suffix()));
    if root.exists() {
        panic!(
            "unique live Docker fixture root already exists: {}",
            root.display()
        );
    }
    root
}

fn new_log_path() -> PathBuf {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/ah-vm-recipe/live-docker");
    fs::create_dir_all(&directory).unwrap_or_else(|error| {
        panic!(
            "create live Docker log directory {}: {error}",
            directory.display()
        )
    });
    directory.join(format!("dependency-first-{}.log", unique_suffix()))
}
