// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixture of the NSP7 delivery tests (`nsp7_bundle_delivery.rs`): a
//! Reprobuild workspace of three repositories whose builds compile C and
//! carry a marker unique to the repository, the Reprobuild cache backend
//! over it with a prepared and a contracted artifact, a plain local Linux VM
//! to deliver to, and the scans and evidence the tests assert on.
//!
//! Everything is real: `repro` (the dev shell's packaged one, or
//! `AH_TEST_REPRO`), Nix, Git, gcc, QEMU/KVM, Canonical's Ubuntu 24.04 cloud
//! image (SHA-256 pinned), cloud-init, OpenSSH.

#![allow(dead_code)]

// cspell:ignore gpgsign outp keygen

use ah_cache_algebra::CacheBackend;
use ah_cache_algebra::protocol::{BundleBackend, BundleRoot, CacheMode, Member, ProduceParams};
use ah_named_starting_points::delivery::{
    DeliveryBundle, SessionDelivery, SshTarget, TargetChannel, TargetDeclaration, TargetOutput,
    export_delivery,
};
use ah_process_output::ReliableOutput;
use ah_reprobuild_cache::delivery::{DeliveryConfig, ReprobuildBackend};
use ah_reprobuild_cache::{BackendConfig, open};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Progress of a long VM test, for the person watching it: stderr, which
/// nextest shows with `--no-capture` and keeps with a failure. Tests have no
/// logger to configure, so this is the one place they print.
#[allow(clippy::disallowed_methods)]
pub fn note(message: impl std::fmt::Display) {
    eprintln!("{message}");
}

/// The environment variable that turns the VM tests on.
pub const GATE: &str = "AH_NSP7_VM_GATE";

/// The repositories of the fixture.
pub const REPOS: [&str; 3] = ["alpha", "beta", "gamma"];
/// The repositories a contracted session keeps.
pub const REMAINING: [&str; 2] = ["alpha", "beta"];
/// The repository it removes.
pub const EXCLUDED: &str = "gamma";
/// The tenant.
pub const TENANT: &str = "acme";

/// The plain base: Canonical's Ubuntu 24.04 cloud image, the base the AWS
/// session image is built from (`tests/nsp10-session-guest/run.sh`).
pub const BASE_IMAGE_URL: &str = "https://cloud-images.ubuntu.com/releases/noble/release-20261017/ubuntu-24.04-server-cloudimg-amd64.img";
/// Its SHA-256.
pub const BASE_IMAGE_SHA256: &str =
    "04e8f2461a16a44e78a370284471f29616cdd9baf1893df25807b71f985b6c94";

/// Whether the VM tests run. They need `/dev/kvm`, QEMU, cloud-localds, Nix
/// with a packaged `repro`, and must run outside Agent Harbor's command
/// trace shim (`just test-nsp7-bundle-delivery` arranges all of it). Off,
/// the test prints why and returns: it is not run, which is not a pass.
pub fn gate(test: &str) -> bool {
    if std::env::var(GATE).as_deref() == Ok("1") {
        let preload = std::env::var("LD_PRELOAD").unwrap_or_default();
        assert!(
            preload.is_empty(),
            "{test}: LD_PRELOAD is set ({preload}); a build under a preload shim records the shim \
             as an input, so nothing it caches can be reused elsewhere. Run it with \
             `just test-nsp7-bundle-delivery`, which starts the tests in a transient user unit"
        );
        true
    } else {
        note(format!(
            "SKIP-LOUD {test}: NOT RUN. Set {GATE}=1 (just test-nsp7-bundle-delivery); it boots a \
             real VM and builds real Reprobuild bundles"
        ));
        false
    }
}

/// The marker of `repo`: its package name, its source's bytes, and so its
/// object file, its records and its checkout.
pub fn marker(repo: &str) -> String {
    format!("marker{repo}7f3e")
}

/// The output of `repo`'s build, relative to its checkout.
pub fn output_of(repo: &str) -> String {
    format!("out/{repo}.o")
}

pub fn run(command: &mut Command, what: &str) -> String {
    let output = command
        .stdin(Stdio::null())
        .reliable_output()
        .unwrap_or_else(|e| panic!("{what}: {e}"));
    assert!(
        output.status.success(),
        "{what} failed ({}):\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn git(dir: &Path, args: &[&str]) -> String {
    run(
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "user.name=fixture",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args),
        &format!("git {args:?}"),
    )
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn nix_build(installable: &str) -> PathBuf {
    let out = run(
        Command::new("nix")
            .args(["build", "--no-link", "--print-out-paths", "--inputs-from"])
            .arg(repo_root())
            .arg(installable),
        &format!("nix build {installable}"),
    );
    PathBuf::from(out.lines().last().expect("a store path").trim())
}

/// The tools the fixture needs from Nix: the nixpkgs the workspace's flake
/// takes, and the static `nix` and `zstd` delivery bundles carry for a
/// target without Nix.
pub struct Tools {
    pub nixpkgs: String,
    pub bootstrap: PathBuf,
    _dir: tempfile::TempDir,
}

pub fn tools() -> Tools {
    let nixpkgs = run(
        Command::new("nix")
            .args(["eval", "--raw", "--inputs-from"])
            .arg(repo_root())
            .arg("nixpkgs#path"),
        "nix eval nixpkgs#path",
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let bootstrap = dir.path().join("bin");
    std::fs::create_dir_all(&bootstrap).expect("bin");
    std::fs::copy(
        nix_build("nixpkgs#pkgsStatic.nix").join("bin/nix"),
        bootstrap.join("nix"),
    )
    .expect("static nix");
    std::fs::copy(
        nix_build("nixpkgs#pkgsStatic.zstd^bin").join("bin/zstd"),
        bootstrap.join("zstd"),
    )
    .expect("static zstd");
    Tools {
        nixpkgs,
        bootstrap,
        _dir: dir,
    }
}

/// Write the fixture workspace at `ws`: the metadata (a Reprobuild workspace
/// with projects `pair` and `all`), the three repositories checked out
/// beside it, and a root flake whose development shell carries the C
/// compiler (the toolchain the build needs), or, with `compiler == false`,
/// a shell without one (`mkShellNoCC`: git, tar and zstd only). Returns each
/// repository's commit.
pub fn write_workspace(ws: &Path, compiler: bool, nixpkgs: &str) -> BTreeMap<String, String> {
    for dir in ["projects", "repos", "url-prefixes"] {
        std::fs::create_dir_all(ws.join(dir)).expect("dir");
    }
    let write = |path: &Path, text: &str| std::fs::write(path, text).expect("write");
    write(
        &ws.join("repro-workspace.toml"),
        "schema = \"reprobuild.workspace.settings.v1\"\n\n[workspace]\nmainline = \"main\"\n",
    );
    write(
        &ws.join(".gitignore"),
        "/.repro/\n/alpha/\n/beta/\n/gamma/\n",
    );
    write(
        &ws.join("url-prefixes/acme.toml"),
        "schema = \"reprobuild.workspace.url-prefix.v1\"\n\n[url-prefix]\nname = \"acme\"\nurl = \"https://example.invalid\"\n",
    );
    for (name, members) in [("pair", &REMAINING[..]), ("all", &REPOS[..])] {
        let listed: Vec<String> = members.iter().map(|m| format!("\"{m}\"")).collect();
        write(
            &ws.join(format!("projects/{name}.toml")),
            &format!(
                "schema = \"reprobuild.workspace.project.v1\"\n\nmember_repos = [{}]\n\n[project]\nname = \"{name}\"\n",
                listed.join(", ")
            ),
        );
    }
    let mut revisions = BTreeMap::new();
    for repo in REPOS {
        write(
            &ws.join(format!("repos/{repo}.toml")),
            &format!(
                "schema = \"reprobuild.workspace.repo.v2\"\n\n[repo]\nname = \"{repo}\"\npath = \"{repo}\"\nurl_prefix = \"acme\"\nmainline = \"main\"\n"
            ),
        );
        let dir = ws.join(repo);
        std::fs::create_dir_all(dir.join("src")).expect("src");
        let m = marker(repo);
        write(
            &dir.join(format!("src/{repo}.c")),
            &format!(
                "const char *{repo}_marker = \"{m}\";\nint {repo}_value(void) {{ return 7; }}\n"
            ),
        );
        write(&dir.join(".gitignore"), "out/\n.repro/\n");
        // One monitored compile; the object file carries the marker.
        write(
            &dir.join("repro.nim"),
            &format!(
                "import std/os\nimport repro_project_dsl\n\npackage {m}:\n  build:\n    let root = activeProviderProjectRoot()\n    let src = root / \"src/{repo}.c\"\n    let outp = root / \"{out}\"\n    createDir(outp.parentDir)\n    let a = buildAction(id = \"{repo}-compile\",\n      call = inlineExecCall(@[\"cc\", \"-c\", src, \"-o\", outp], root),\n      inputs = @[src], outputs = @[outp],\n      dependencyPolicy = automaticMonitorPolicy())\n    defaultBuildAction(a)\n",
                out = output_of(repo)
            ),
        );
        run(
            Command::new("git").arg("-C").arg(&dir).args(["init", "-q", "-b", "main"]),
            "git init",
        );
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "fixture"]);
        git(
            &dir,
            &[
                "remote",
                "add",
                "origin",
                &format!("https://example.invalid/{repo}"),
            ],
        );
        revisions.insert(
            repo.to_string(),
            git(&dir, &["rev-parse", "HEAD"]).trim().to_string(),
        );
    }
    let shell = if compiler {
        "pkgs.mkShell {\n        packages = [ pkgs.git pkgs.gnutar pkgs.zstd pkgs.stdenv.cc ];\n      }"
    } else {
        "pkgs.mkShellNoCC {\n        packages = [ pkgs.git pkgs.gnutar pkgs.zstd ];\n      }"
    };
    write(
        &ws.join("flake.nix"),
        &format!(
            "{{\n  inputs.nixpkgs.url = \"path:{nixpkgs}\";\n  outputs = {{ self, nixpkgs }}:\n    let pkgs = nixpkgs.legacyPackages.x86_64-linux;\n    in {{\n      devShells.x86_64-linux.default = {shell};\n    }};\n}}\n"
        ),
    );
    run(
        Command::new("git").arg("-C").arg(ws).args(["init", "-q", "-b", "main"]),
        "git init",
    );
    git(ws, &["add", "flake.nix"]);
    run(
        Command::new("nix").args(["flake", "lock"]).current_dir(ws),
        "nix flake lock",
    );
    git(ws, &["add", "-A"]);
    git(ws, &["commit", "-q", "-m", "workspace"]);
    std::fs::create_dir_all(ws.join(".repro")).expect(".repro");
    write(
        &ws.join(".repro/workspace-state.toml"),
        "schema = \"reprobuild.workspace.state.v1\"\n\n[workspace]\nproject = \"pair\"\nprojects = [\"pair\"]\n",
    );
    revisions
}

/// The selection of `ids` at their commits, as the backend takes it.
pub fn members(revisions: &BTreeMap<String, String>, ids: &[&str]) -> BTreeMap<String, Member> {
    ids.iter()
        .map(|id| {
            (
                id.to_string(),
                Member {
                    revision: revisions[*id].clone(),
                    path: id.to_string(),
                },
            )
        })
        .collect()
}

/// The prepared starting point and a contracted session of it.
pub struct Fixture {
    pub base: tempfile::TempDir,
    pub workspace: PathBuf,
    pub revisions: BTreeMap<String, String>,
    pub backend: ReprobuildBackend,
    pub store: PathBuf,
    pub publication: String,
    pub session: String,
    pub tools: Tools,
}

/// The backend over `store`, in `mode`.
pub fn backend(store: &Path, mode: CacheMode, tools: &Tools) -> ReprobuildBackend {
    let config = BackendConfig {
        repro: std::env::var("AH_TEST_REPRO").unwrap_or_else(|_| "repro".to_string()),
        repro_store_root: None,
        tool_provisioning: Some("path".to_string()),
        delivery: DeliveryConfig {
            bootstrap_tools: Some(tools.bootstrap.clone()),
            ..Default::default()
        },
    };
    open(&config, store, mode).expect("open the Reprobuild backend")
}

pub fn produce(
    backend: &ReprobuildBackend,
    workspace: &Path,
    revisions: &BTreeMap<String, String>,
    ids: &[&str],
    tenant: &str,
) -> String {
    backend
        .produce(ProduceParams {
            tenant: tenant.to_string(),
            members: members(revisions, ids),
            configuration: Default::default(),
            toolchain: Default::default(),
            workspace_root: workspace.display().to_string(),
        })
        .unwrap_or_else(|e| panic!("produce {ids:?}: {e:?}"))
        .identity
}

/// A whole-workspace Reprobuild starting point over all three repositories
/// (the publication's artifact) and the artifact of a session that removed
/// `gamma` (the rebuild path of a whole-workspace backend: produced over the
/// remaining selection, NSP4). The session's working tree is the workspace,
/// in which `gamma` is still checked out, as a composable session's view
/// keeps a removed repository parked beside the others: the delivery must
/// leave it out.
pub fn fixture(compiler: bool) -> Fixture {
    let tools = tools();
    // Short, absolute and outside the repository: these paths are the
    // bundle's roots, which the target provides exactly.
    let base = tempfile::Builder::new().prefix("nsp7-").tempdir_in("/tmp").expect("base");
    let workspace = base.path().join("ws");
    std::fs::create_dir_all(&workspace).expect("ws");
    let revisions = write_workspace(&workspace, compiler, &tools.nixpkgs);
    let store = base.path().join("backend");
    let backend = backend(&store, CacheMode::WholeWorkspace, &tools);
    let publication = produce(&backend, &workspace, &revisions, &REPOS, TENANT);
    let session = produce(&backend, &workspace, &revisions, &REMAINING, TENANT);
    assert_ne!(publication, session);
    Fixture {
        base,
        workspace,
        revisions,
        backend,
        store,
        publication,
        session,
        tools,
    }
}

impl Fixture {
    pub fn identity(&self) -> BundleBackend {
        let described = self.backend.describe().expect("describe");
        BundleBackend {
            name: described.name,
            version: described.version,
            mode: described.mode,
        }
    }

    /// The contracted session's delivery.
    pub fn delivery(&self) -> SessionDelivery {
        SessionDelivery {
            tenant: TENANT.to_string(),
            backend: self.identity(),
            publication_artifact: self.publication.clone(),
            session_artifact: self.session.clone(),
            workspace_root: self.workspace.clone(),
        }
    }

    /// Export `delivery` as `name` under the fixture's bundle directory.
    pub fn export(&self, delivery: &SessionDelivery, name: &str) -> DeliveryBundle {
        let dir = self.base.path().join("bundles");
        std::fs::create_dir_all(&dir).expect("bundles");
        let started = Instant::now();
        let bundle = export_delivery(&self.backend, delivery, &dir.join(name))
            .unwrap_or_else(|e| panic!("export {name}: {e}"));
        note(format!(
            "[nsp7] exported {name}: {} bytes, {}, in {:?}",
            std::fs::metadata(&bundle.path).map(|m| m.len()).unwrap_or(0),
            bundle.digest,
            started.elapsed()
        ));
        bundle
    }

    /// The SHA-256 of `repo`'s output in the exporter's layout.
    pub fn output_digest(&self, repo: &str) -> String {
        ah_cache_algebra::digest::file_address(&self.workspace.join(repo).join(output_of(repo)))
            .expect("the delivery build wrote the output")
    }
}

/// A plain local Linux VM: a copy-on-write overlay of the pinned Ubuntu
/// cloud image, no Agent Harbor and no starting-point layer, reached over
/// SSH on a loopback port forwarded by QEMU's user-mode network.
pub struct PlainVm {
    pub process: VmProcess,
    pub target: SshTarget,
}

/// The QEMU process of a plain VM and its directory (overlay disk, seed,
/// serial log); killed when dropped.
pub struct VmProcess {
    pub dir: tempfile::TempDir,
    child: Child,
    /// The loopback port forwarded to the guest's port 22.
    pub port: u16,
}

fn base_image() -> PathBuf {
    if let Ok(path) = std::env::var("AH_NSP7_BASE_IMAGE") {
        let path = PathBuf::from(path);
        check_base_image(&path);
        return path;
    }
    // Under the build's target directory: the test runner gives every run
    // a fresh HOME-like cache, which would download the image each time.
    let cache = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("nsp7");
    std::fs::create_dir_all(&cache).expect("cache");
    let image = cache.join("ubuntu-24.04-server-cloudimg-amd64.img");
    if !image.is_file() {
        let part = cache.join("download.part");
        run(
            Command::new("curl").args(["-fsSL", "-o"]).arg(&part).arg(BASE_IMAGE_URL),
            "download the base image",
        );
        std::fs::rename(&part, &image).expect("rename");
    }
    check_base_image(&image);
    image
}

fn check_base_image(path: &Path) {
    let digest = ah_cache_algebra::digest::file_address(path).expect("read the base image");
    assert_eq!(
        digest,
        format!("sha256:{BASE_IMAGE_SHA256}"),
        "{} is not the pinned base image",
        path.display()
    );
}

/// A loopback port nothing listens on now.
pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("port")
        .port()
}

impl VmProcess {
    /// Start a fresh VM named `name` from the pinned base image, whose
    /// cloud-init reads `user_data` (NoCloud), with the guest's SSH port
    /// forwarded to `127.0.0.1:port`. Does not wait for it.
    pub fn start(name: &str, user_data: &str, port: u16) -> Self {
        assert!(
            std::fs::metadata("/dev/kvm").is_ok(),
            "/dev/kvm is not usable on this host"
        );
        let base = base_image();
        let dir = tempfile::Builder::new()
            .prefix(&format!("nsp7-vm-{name}-"))
            .tempdir()
            .expect("vm dir");
        std::fs::write(dir.path().join("user-data"), user_data).expect("user-data");
        std::fs::write(
            dir.path().join("meta-data"),
            format!("instance-id: nsp7-{name}\nlocal-hostname: nsp7-{name}\n"),
        )
        .expect("meta-data");
        run(
            Command::new("cloud-localds")
                .arg(dir.path().join("seed.iso"))
                .arg(dir.path().join("user-data"))
                .arg(dir.path().join("meta-data")),
            "cloud-localds",
        );
        let disk = dir.path().join("disk.qcow2");
        run(
            Command::new("qemu-img")
                .args(["create", "-q", "-f", "qcow2", "-F", "qcow2", "-b"])
                .arg(&base)
                .arg(&disk)
                .arg("20G"),
            "qemu-img create",
        );
        let child = Command::new("qemu-system-x86_64")
            .args([
                "-enable-kvm",
                "-cpu",
                "host",
                "-m",
                "4096",
                "-smp",
                "4",
                "-drive",
            ])
            .arg(format!("file={},if=virtio,format=qcow2", disk.display()))
            .arg("-drive")
            .arg(format!(
                "file={},media=cdrom",
                dir.path().join("seed.iso").display()
            ))
            .arg("-nic")
            .arg(format!("user,hostfwd=tcp:127.0.0.1:{port}-:22"))
            .args(["-display", "none", "-serial"])
            .arg(format!("file:{}", dir.path().join("serial.log").display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("qemu-system-x86_64");
        Self { dir, child, port }
    }

    /// The exit status, when QEMU has exited.
    pub fn exited(&mut self) -> Option<std::process::ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    /// The serial log, for a failure's diagnostic.
    pub fn serial_log(&self) -> PathBuf {
        self.dir.path().join("serial.log")
    }
}

impl Drop for VmProcess {
    fn drop(&mut self) {
        // Our own child: QEMU started above.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl PlainVm {
    /// Boot a fresh VM named `name` and wait for SSH and cloud-init.
    pub fn boot(name: &str) -> Self {
        let key_dir = tempfile::Builder::new()
            .prefix(&format!("nsp7-key-{name}-"))
            .tempdir()
            .expect("key dir");
        let key = key_dir.path().join("key");
        run(
            Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(&key),
            "ssh-keygen",
        );
        let public = std::fs::read_to_string(key.with_extension("pub")).expect("pub");
        let port = free_port();
        let process = VmProcess::start(
            name,
            &format!(
                "#cloud-config\nssh_authorized_keys:\n  - {}\npackage_update: false\npackage_upgrade: false\n",
                public.trim()
            ),
            port,
        );
        // The key lives beside the VM's own files.
        let kept = process.dir.path().join("key");
        std::fs::rename(&key, &kept).expect("keep the key");
        let mut vm = Self {
            target: SshTarget {
                declaration: TargetDeclaration::without_images(format!("local-vm/{name}")),
                host: "127.0.0.1".to_string(),
                port,
                user: "ubuntu".to_string(),
                key: kept,
                known_hosts: None,
                host_key_alias: None,
                session_account: None,
            },
            process,
        };
        let deadline = Instant::now() + Duration::from_secs(600);
        loop {
            if let Ok(out) = vm.target.run("cloud-init status --wait >/dev/null 2>&1; echo up") {
                if out.stdout.contains("up") {
                    break;
                }
            }
            if let Some(status) = vm.process.exited() {
                panic!(
                    "the VM exited before SSH came up ({status}); serial: {}",
                    vm.process.serial_log().display()
                );
            }
            assert!(
                Instant::now() < deadline,
                "the VM's SSH did not come up in 600 s"
            );
            std::thread::sleep(Duration::from_secs(5));
        }
        note(format!("[nsp7] VM {name} is up on 127.0.0.1:{port}"));
        vm
    }

    /// Run `script` as root on the VM.
    pub fn sh(&mut self, script: &str) -> TargetOutput {
        self.target.run(script).expect("ssh")
    }

    /// The vacuity guard of a plain base: no Nix, no C compiler, no `repro`,
    /// none of the bundle's roots.
    pub fn assert_plain(&mut self, roots: &[BundleRoot]) {
        let mut script = String::from(
            "[ ! -e /nix ] || echo 'PRESENT /nix'\n\
             for t in cc gcc repro nix-store; do command -v $t >/dev/null 2>&1 && echo \"PRESENT $t\"; done\n",
        );
        for root in roots {
            script.push_str(&format!(
                "[ ! -e '{p}' ] || echo 'PRESENT {p}'\n",
                p = root.path
            ));
        }
        script.push_str("echo checked\n");
        let out = self.sh(&script);
        assert!(out.stdout.contains("checked"), "{out:?}");
        assert!(
            !out.stdout.contains("PRESENT"),
            "the base is not plain: {}",
            out.stdout
        );
    }

    /// A digest of everything under the delivery's roots and `/nix` (paths,
    /// kinds, sizes, modes and contents), with the listing.
    pub fn cache_snapshot(&mut self, roots: &[BundleRoot]) -> (String, String) {
        let mut script = String::from("set -uo pipefail\nlist() {\n");
        let mut paths: Vec<String> = roots.iter().map(|r| r.path.clone()).collect();
        paths.push("/nix".to_string());
        for p in &paths {
            script.push_str(&format!(
                "  if [ -e '{p}' ]; then find '{p}' -printf '%p %y %s %m\\n' | sort; \
                 find '{p}' -type f -print0 | sort -z | xargs -0 -r sha256sum; \
                 else echo 'absent {p}'; fi\n"
            ));
        }
        script.push_str("}\nlist > /var/tmp/nsp7-snapshot\nsha256sum /var/tmp/nsp7-snapshot | cut -d' ' -f1\ncat /var/tmp/nsp7-snapshot\n");
        let out = self.sh(&script);
        assert_eq!(out.status, 0, "{out:?}");
        let (digest, listing) = out.stdout.split_once('\n').unwrap_or((&out.stdout, ""));
        (digest.trim().to_string(), listing.to_string())
    }

    /// Build `repo` of the delivered workspace on the VM in the activated
    /// environment, with the engine's cache evidence. Returns the exit
    /// status, the build's output and its report.
    pub fn build(
        &mut self,
        activate: &str,
        workspace: &Path,
        repo: &str,
    ) -> (i32, String, Option<Value>) {
        self.build_as(activate, workspace, repo, None)
    }

    /// [`Self::build`] as `user` (`runuser`), or as root with `None`. The
    /// report and the log are written where the user can.
    pub fn build_as(
        &mut self,
        activate: &str,
        workspace: &Path,
        repo: &str,
        user: Option<&str>,
    ) -> (i32, String, Option<Value>) {
        let report = format!("/var/tmp/nsp7-report-{repo}.json");
        let runas = user.map(|u| format!("runuser -u '{u}' -- ")).unwrap_or_default();
        let script = format!(
            "rm -f '{report}' /var/tmp/nsp7-build-{repo}.log\n\
             {runas}env -i PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin bash -c \
             '. \"$0\" && cd \"$1\" && exec repro build --measure=trace,cache-evidence --write-report=\"$2\"' \
             '{activate}' '{dir}' '{report}' > /var/tmp/nsp7-build-{repo}.log 2>&1\n\
             echo \"status=$?\"\ncat /var/tmp/nsp7-build-{repo}.log\necho '-----REPORT-----'\ncat '{report}' 2>/dev/null || true\n",
            dir = workspace.join(repo).display()
        );
        let out = self.sh(&script);
        let (head, report) = out.stdout.split_once("-----REPORT-----").unwrap_or((&out.stdout, ""));
        let status = head
            .lines()
            .find_map(|l| l.strip_prefix("status="))
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(-1);
        let report = serde_json::from_str(report.trim()).ok();
        (status, head.to_string(), report)
    }
}

/// One action of a build report: its id, whether it launched, the cache
/// decision and why it missed.
#[derive(Debug, Clone)]
pub struct ActionEvidence {
    pub id: String,
    pub launched: bool,
    pub decision: String,
    pub miss: String,
}

/// Every action of a report: the graph's actions and the engine's own
/// edges (provider compile, interface extraction).
pub fn evidence(report: &Value) -> Vec<ActionEvidence> {
    let mut out = Vec::new();
    for key in [
        "actions",
        "providerCompileActions",
        "interfaceExtractActions",
    ] {
        for action in report.get(key).and_then(Value::as_array).into_iter().flatten() {
            out.push(ActionEvidence {
                id: action["id"].as_str().unwrap_or("").to_string(),
                launched: action.get("launched").and_then(Value::as_bool).unwrap_or(false),
                decision: action
                    .get("cacheDecision")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                miss: action
                    .get("cacheMissReason")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            });
        }
    }
    out
}

/// Flip one byte of a copy of `bundle`: the first byte of the comment line
/// of the bundle's own `restore.sh` that names it, which no part digest of
/// Reprobuild's covers, so only the bundle's digest can catch it.
pub fn flipped_copy(bundle: &Path, to: &Path) -> u64 {
    std::fs::copy(bundle, to).expect("copy");
    let needle = b"# restore.sh \xe2\x80\x94 generated by `repro bundle create`";
    let offset = find(to, needle).expect("the bundle holds restore.sh");
    let mut file = std::fs::OpenOptions::new().read(true).write(true).open(to).expect("open");
    file.seek(SeekFrom::Start(offset + 2)).expect("seek");
    let mut byte = [0u8; 1];
    file.read_exact(&mut byte).expect("read");
    byte[0] ^= 0x20; // `r` → `R`: still a comment, the script runs the same
    file.seek(SeekFrom::Start(offset + 2)).expect("seek");
    file.write_all(&byte).expect("write");
    offset + 2
}

/// The offset of the first `needle` in the file, streamed.
pub fn find(path: &Path, needle: &[u8]) -> Option<u64> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut buffer = vec![0u8; 1 << 20];
    let mut carry: Vec<u8> = Vec::new();
    let mut base: u64 = 0;
    loop {
        let n = file.read(&mut buffer).ok()?;
        if n == 0 {
            return None;
        }
        let mut window = std::mem::take(&mut carry);
        let start = base - window.len() as u64;
        window.extend_from_slice(&buffer[..n]);
        if let Some(i) = window.windows(needle.len()).position(|w| w == needle) {
            return Some(start + i as u64);
        }
        let keep = needle.len().saturating_sub(1).min(window.len());
        carry = window[window.len() - keep..].to_vec();
        base += n as u64;
    }
}

/// How many times `needle` occurs in the bytes `reader` yields.
fn count_in(mut reader: impl Read, needle: &[u8]) -> usize {
    let mut buffer = vec![0u8; 1 << 20];
    let mut carry: Vec<u8> = Vec::new();
    let mut count = 0;
    loop {
        let n = reader.read(&mut buffer).expect("read");
        if n == 0 {
            return count;
        }
        let mut window = std::mem::take(&mut carry);
        window.extend_from_slice(&buffer[..n]);
        count += window.windows(needle.len()).filter(|w| *w == needle).count();
        let keep = needle.len().saturating_sub(1).min(window.len());
        carry = window[window.len() - keep..].to_vec();
    }
}

/// Where a scan found `needle`, by what was scanned.
pub type Hits = BTreeMap<String, usize>;

/// List and scan everything a delivery bundle holds for `needle`: the
/// bundle's own files and their names; every half (Nix, sources, native
/// store), decompressed, which shows each archived file's name and bytes;
/// and every Git object of every checkout the sources half carries
/// (expanded, since Git stores them compressed). Returns the places it
/// occurs, and the listing of the bundle's members.
pub fn scan_bundle(bundle: &Path, needle: &str) -> (Hits, Vec<String>) {
    let needle = needle.as_bytes();
    let dir = tempfile::tempdir().expect("scan dir");
    let listing: Vec<String> = run(Command::new("tar").arg("-tf").arg(bundle), "tar -t")
        .lines()
        .map(str::to_string)
        .collect();
    run(
        Command::new("tar").arg("-xf").arg(bundle).arg("-C").arg(dir.path()),
        "tar -x",
    );
    let mut hits = Hits::new();
    let mut tally = |what: String, count: usize| {
        if count > 0 {
            *hits.entry(what).or_default() += count;
        }
    };
    tally(
        "the bundle's member names".into(),
        count_in(listing.join("\n").as_bytes(), needle),
    );
    let mut halves = Vec::new();
    for entry in walk(dir.path()) {
        let relative = entry.strip_prefix(dir.path()).expect("prefix").display().to_string();
        let name = entry.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("part-") {
            halves.insert(0, entry.parent().expect("half").to_path_buf());
            continue;
        }
        tally(
            relative,
            count_in(std::fs::File::open(&entry).expect("open"), needle),
        );
    }
    halves.sort();
    halves.dedup();
    for half in halves {
        let mut parts: Vec<PathBuf> = std::fs::read_dir(&half)
            .expect("half")
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("part-"))
            })
            .collect();
        parts.sort();
        let label = half.strip_prefix(dir.path()).expect("prefix").display().to_string();
        // The parts are slices of one zstd stream: decompress them joined.
        let mut zstd = joined_zstd(&parts)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("zstd");
        let count = count_in(zstd.stdout.take().expect("stdout"), needle);
        let status = zstd.wait().expect("zstd");
        assert!(status.success(), "decompressing {label} failed");
        tally(format!("{label} (decompressed)"), count);
        if label.contains("/sources/") || label.starts_with("bundle/ah-delivery/sources") {
            // The checkouts: expand every Git object.
            let unpacked = tempfile::tempdir().expect("unpacked");
            let mut decompress = joined_zstd(&parts).stdout(Stdio::piped()).spawn().expect("zstd");
            let status = Command::new("tar")
                .arg("-x")
                .arg("-C")
                .arg(unpacked.path())
                .stdin(decompress.stdout.take().expect("stdout"))
                .status()
                .expect("tar");
            assert!(status.success() && decompress.wait().expect("zstd").success());
            for git_dir in walk_dirs(unpacked.path()).into_iter().filter(|d| d.ends_with(".git")) {
                let objects = Command::new("git")
                    .arg("--git-dir")
                    .arg(&git_dir)
                    .args(["cat-file", "--batch-all-objects", "--batch"])
                    .stdin(Stdio::null())
                    .reliable_output()
                    .expect("git cat-file");
                tally(
                    format!(
                        "{label}: Git objects of {}",
                        git_dir.strip_prefix(unpacked.path()).expect("p").display()
                    ),
                    count_in(&objects.stdout[..], needle),
                );
            }
        }
    }
    (hits, listing)
}

/// `cat <parts> | zstd -dc`, failing when either fails.
fn joined_zstd(parts: &[PathBuf]) -> Command {
    let mut command = Command::new("bash");
    command
        .args([
            "-c",
            "set -o pipefail; cat \"$@\" | zstd -dc --no-progress",
            "joined-zstd",
        ])
        .args(parts)
        .stderr(Stdio::piped());
    command
}

fn walk(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read_dir").flatten() {
            let path = entry.path();
            let kind = entry.file_type().expect("type");
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file() {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn walk_dirs(root: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read_dir").flatten() {
            if entry.file_type().expect("type").is_dir() {
                dirs.push(entry.path());
                stack.push(entry.path());
            }
        }
    }
    dirs
}
