// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AH6 gate `t_ah_cloud_no_leak`: the `cloud-vm` sandbox-job substrate never
//! strands a billable instance, even when the controller is killed in the
//! middle of the lifecycle.
//!
//! Spec: `specs/REST-Service/Direct-Sandbox-Launch.md` § "The `cloud-vm`
//! substrate (AH6)"; rules R1–R7 of `specs/Using-Agent-Harbor-for-CI-Purposes.md`.
//!
//! What is real: the `ah` binary and its daemon (`ah daemon serve`, its REST
//! server, job ledger, lease DB and lease reconciler), the production AWS EC2
//! adapter (`AwsEc2Orchestrator`, its EC2 Query-API wire format, `ClientToken`
//! idempotency, tags, `InstanceInitiatedShutdownBehavior`), and `ah gc
//! cloud-vms`. The controller is killed with SIGKILL, so no cleanup code runs.
//!
//! MOCK JUSTIFICATION (the one test double): `FakeEc2` stands in for the AWS
//! EC2 API. A test that must create, strand and count billable instances
//! cannot use a real cloud account in CI (cost, credentials, and a leak in the
//! code under test would be a real leak), and no local EC2 implementation is in
//! the dev environment. The fake implements exactly the three Query-API actions
//! the adapter calls (RunInstances, DescribeInstances with tag filters,
//! TerminateInstances) with EC2's semantics for what this gate depends on:
//! `ClientToken` idempotency, tag filters, terminated instances disappearing
//! from lists, and `InstanceInitiatedShutdownBehavior=terminate` making a guest
//! power-off terminate the instance. It runs in the test process, so its state
//! (the "cloud") outlives every controller process the test kills.
//!
//! Each test writes its diagnostic trail under
//! `target/test-logs/sandbox_jobs_cloud_vm/`; on failure the path is printed.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use ah_rest_api_contract::sandbox_jobs::{
    CreateSandboxJobRequest, SandboxJob, SandboxJobState, SandboxSubstrate,
    SandboxTerminationReason,
};

const AH: &str = env!("CARGO_BIN_EXE_ah");

// ===========================================================================
// FakeEc2 — see the MOCK JUSTIFICATION above.
// ===========================================================================

#[derive(Debug, Clone)]
struct Instance {
    state: &'static str,
    tags: BTreeMap<String, String>,
    terminate_on_shutdown: bool,
    user_data: String,
    instance_type: String,
    launch_time: String,
}

#[derive(Default)]
struct Ec2State {
    instances: BTreeMap<String, Instance>,
    client_tokens: HashMap<String, String>,
    next: u64,
    /// While set, RunInstances creates the instance and then does not answer
    /// until released: the "cloud accepted, controller not yet told" window.
    hold_run_instances: bool,
    run_instances_calls: u64,
    terminate_calls: Vec<String>,
    /// When each owner-wide inventory (a DescribeInstances filtered by
    /// `ah-owner` alone, i.e. a reconciler scan) and each terminate arrived.
    owner_scans: Vec<Instant>,
    terminate_log: Vec<(Instant, String)>,
}

struct FakeEc2 {
    port: u16,
    state: Arc<(Mutex<Ec2State>, Condvar)>,
}

impl FakeEc2 {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new((Mutex::new(Ec2State::default()), Condvar::new()));
        let st = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let st = st.clone();
                std::thread::spawn(move || handle(stream, st));
            }
        });
        Self { port, state }
    }

    fn endpoint(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn with<T>(&self, f: impl FnOnce(&mut Ec2State) -> T) -> T {
        let (m, cv) = &*self.state;
        let out = f(&mut m.lock().unwrap());
        cv.notify_all();
        out
    }

    fn set_hold(&self, hold: bool) {
        self.with(|s| s.hold_run_instances = hold);
    }

    /// Billable (non-terminated) instances.
    fn live(&self) -> Vec<(String, Instance)> {
        self.with(|s| {
            s.instances
                .iter()
                .filter(|(_, i)| i.state != "terminated")
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
    }

    fn live_for(&self, deployment: &str) -> Vec<(String, Instance)> {
        self.live()
            .into_iter()
            .filter(|(_, i)| i.tags.get("ah-owner").map(String::as_str) == Some(deployment))
            .collect()
    }

    /// The guest powers itself off (the job's command ended).
    fn guest_power_off(&self, id: &str) {
        self.with(|s| {
            if let Some(i) = s.instances.get_mut(id) {
                i.state = if i.terminate_on_shutdown {
                    "terminated"
                } else {
                    "stopped"
                };
            }
        });
    }

    /// An instance this deployment never created (no AH tags) — must survive.
    fn add_foreign(&self) -> String {
        self.with(|s| {
            s.next += 1;
            let id = format!("i-foreign{:08x}", s.next);
            s.instances.insert(
                id.clone(),
                Instance {
                    state: "running",
                    tags: BTreeMap::from([("Name".to_string(), "not-ours".to_string())]),
                    terminate_on_shutdown: false,
                    user_data: String::new(),
                    instance_type: "t3.micro".into(),
                    launch_time: "2026-01-01T00:00:00Z".into(),
                },
            );
            id
        })
    }

    fn wait_until(&self, timeout: Duration, mut pred: impl FnMut(&Ec2State) -> bool) -> bool {
        let (m, cv) = &*self.state;
        let deadline = Instant::now() + timeout;
        let mut g = m.lock().unwrap();
        loop {
            if pred(&g) {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            g = cv.wait_timeout(g, deadline - now).unwrap().0;
        }
    }
}

fn handle(mut stream: TcpStream, st: Arc<(Mutex<Ec2State>, Condvar)>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let mut len = 0usize;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).is_err() || h == "\r\n" || h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0u8; len];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    let form: HashMap<String, String> = url::form_urlencoded::parse(&body).into_owned().collect();
    let (status, xml) = dispatch(&form, &st);
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
        xml.len()
    );
    let _ = stream.write_all(resp.as_bytes());
}

fn indexed(form: &HashMap<String, String>, prefix: &str) -> Vec<(String, String)> {
    // TagSpecification.N.Tag.M.{Key,Value} for N = the instance spec.
    let mut out = Vec::new();
    for m in 1.. {
        let (Some(k), Some(v)) = (
            form.get(&format!("{prefix}.Tag.{m}.Key")),
            form.get(&format!("{prefix}.Tag.{m}.Value")),
        ) else {
            break;
        };
        out.push((k.clone(), v.clone()));
    }
    out
}

fn dispatch(
    form: &HashMap<String, String>,
    st: &Arc<(Mutex<Ec2State>, Condvar)>,
) -> (String, String) {
    let (m, cv) = &**st;
    let action = form.get("Action").cloned().unwrap_or_default();
    match action.as_str() {
        "RunInstances" => {
            let mut g = m.lock().unwrap();
            g.run_instances_calls += 1;
            let token = form.get("ClientToken").cloned().unwrap_or_default();
            let id = match g.client_tokens.get(&token).filter(|_| !token.is_empty()) {
                Some(id) => id.clone(), // EC2 ClientToken idempotency
                None => {
                    g.next += 1;
                    let id = format!("i-{:017x}", g.next);
                    let mut tags = BTreeMap::new();
                    for n in 1..=4 {
                        let p = format!("TagSpecification.{n}");
                        if form.get(&format!("{p}.ResourceType")).map(String::as_str)
                            == Some("instance")
                        {
                            tags.extend(indexed(form, &p));
                        }
                    }
                    let ud = form.get("UserData").cloned().unwrap_or_default();
                    use base64::Engine as _;
                    let user_data = base64::engine::general_purpose::STANDARD
                        .decode(ud)
                        .map(|b| String::from_utf8_lossy(&b).into_owned())
                        .unwrap_or_default();
                    g.instances.insert(
                        id.clone(),
                        Instance {
                            state: "running",
                            tags,
                            terminate_on_shutdown: form
                                .get("InstanceInitiatedShutdownBehavior")
                                .map(String::as_str)
                                == Some("terminate"),
                            user_data,
                            instance_type: form.get("InstanceType").cloned().unwrap_or_default(),
                            launch_time: chrono::Utc::now().to_rfc3339(),
                        },
                    );
                    if !token.is_empty() {
                        g.client_tokens.insert(token, id.clone());
                    }
                    id
                }
            };
            cv.notify_all();
            while g.hold_run_instances {
                g = cv.wait(g).unwrap();
            }
            (
                "200 OK".into(),
                format!(
                    "<RunInstancesResponse><instancesSet><item><instanceId>{id}</instanceId></item></instancesSet></RunInstancesResponse>"
                ),
            )
        }
        "DescribeInstances" => {
            let mut filters = Vec::new();
            for n in 1.. {
                let Some(name) = form.get(&format!("Filter.{n}.Name")) else {
                    break;
                };
                let value = form.get(&format!("Filter.{n}.Value.1")).cloned().unwrap_or_default();
                if let Some(key) = name.strip_prefix("tag:") {
                    filters.push((key.to_string(), value));
                }
            }
            let mut g = m.lock().unwrap();
            if filters.len() == 1 && filters[0].0 == "ah-owner" {
                g.owner_scans.push(Instant::now());
            }
            let mut xml =
                String::from("<DescribeInstancesResponse><reservationSet><item><instancesSet>");
            for (id, i) in &g.instances {
                if !filters.iter().all(|(k, v)| i.tags.get(k) == Some(v)) {
                    continue;
                }
                xml.push_str(&format!(
                    "<item><instanceId>{id}</instanceId><instanceState><code>0</code><name>{}</name></instanceState><launchTime>{}</launchTime><tagSet>",
                    i.state, i.launch_time
                ));
                for (k, v) in &i.tags {
                    xml.push_str(&format!("<item><key>{k}</key><value>{v}</value></item>"));
                }
                xml.push_str("</tagSet></item>");
            }
            xml.push_str("</instancesSet></item></reservationSet></DescribeInstancesResponse>");
            ("200 OK".into(), xml)
        }
        "TerminateInstances" => {
            let mut g = m.lock().unwrap();
            let id = form.get("InstanceId.1").cloned().unwrap_or_default();
            g.terminate_calls.push(id.clone());
            g.terminate_log.push((Instant::now(), id.clone()));
            let found = match g.instances.get_mut(&id) {
                Some(i) => {
                    i.state = "terminated";
                    true
                }
                None => false,
            };
            cv.notify_all();
            if found {
                ("200 OK".into(), "<TerminateInstancesResponse/>".into())
            } else {
                (
                    "400 Bad Request".into(),
                    format!(
                        "<Response><Errors><Error><Code>InvalidInstanceID.NotFound</Code><Message>{id}</Message></Error></Errors></Response>"
                    ),
                )
            }
        }
        other => (
            "400 Bad Request".into(),
            format!(
                "<Response><Errors><Error><Code>InvalidAction</Code><Message>{other}</Message></Error></Errors></Response>"
            ),
        ),
    }
}

// ===========================================================================
// Controller harness: a real `ah daemon serve`, killable.
// ===========================================================================

struct Controller {
    _tmp: tempfile::TempDir,
    state: tempfile::TempDir,
    root: PathBuf,
    log_path: PathBuf,
    log: std::fs::File,
    deployment: String,
    ec2_endpoint: String,
    child: Option<Child>,
    client: reqwest::Client,
}

impl Controller {
    fn new(test: &str, ec2: &FakeEc2) -> Self {
        let tmp = tempfile::Builder::new().prefix("ah-cvm-").tempdir_in("/tmp").unwrap();
        let root = tmp.path().to_path_buf();
        for d in ["ah-home", "work"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/sandbox_jobs_cloud_vm");
        std::fs::create_dir_all(&log_dir).unwrap();
        let log_path = log_dir.join(format!("{test}-{}.log", std::process::id()));
        let log = std::fs::File::create(&log_path).unwrap();
        let state = tempfile::Builder::new()
            .prefix("ah-cvm-state-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .unwrap();
        Self {
            _tmp: tmp,
            state,
            root,
            log_path,
            log,
            deployment: format!("ah6-{test}-{}", std::process::id()).replace('_', "-"),
            ec2_endpoint: ec2.endpoint(),
            child: None,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
        }
    }

    fn note(&mut self, msg: impl AsRef<str>) {
        let _ = writeln!(self.log, "{}", msg.as_ref());
    }

    fn fail(&mut self, msg: impl AsRef<str>) -> ! {
        self.note(format!("FAILED: {}", msg.as_ref()));
        panic!("{}\nfull log: {}", msg.as_ref(), self.log_path.display());
    }

    fn pid_file(&self) -> PathBuf {
        self.root.join("daemon.pid")
    }

    fn ledger_dir(&self) -> PathBuf {
        self.state.path().join("sandbox-jobs")
    }

    fn db_path(&self) -> PathBuf {
        self.state.path().join("daemon.sqlite")
    }

    fn ah(&self) -> Command {
        let mut cmd = Command::new(AH);
        cmd.current_dir(self.root.join("work"))
            .env("AH_HOME", self.root.join("ah-home"))
            // `ah server start` is not an auto-started daemon: with no log
            // file it logs to the standard acp-access-point.log, which with
            // the real HOME is the user's own log directory, and the
            // test-harness guard refuses that (outside dev mode, which moves
            // it into a worktree namespace). Every `ah` here logs in the
            // test's root instead.
            .env("AH_LOG_FILE", self.root.join("ah.log"))
            .env("XDG_STATE_HOME", self.state.path())
            .env("AH_DAEMON_PID_FILE", self.pid_file())
            .env("AH_DAEMON_CONTROL_SOCK", self.root.join("d.sock"))
            .env("AH_DAEMON_DB_PATH", self.db_path())
            .env("AH_REST_PORT", "0")
            .env("AH_PREWARM_ENABLED", "false")
            .env("AH_FS_RECONCILE_ENABLED", "0")
            .env("AH_CMDTRACE_LOG", "0")
            .env("STACKABLE_HOOKS_LOG", "0")
            .env("RUST_LOG", "info,ah::sandbox_jobs::cloud_vm=debug")
            .env("AH_DEPLOYMENT_ID", &self.deployment)
            // The cloud-vm substrate under test.
            .env("AH_SANDBOX_CLOUD_VM_ORCHESTRATOR", "aws-ec2")
            .env("AH_SANDBOX_CLOUD_VM_IMAGE", "ami-0ah6test")
            .env("AH_SANDBOX_CLOUD_VM_EXPIRY_REAPER", "test: ah gc cloud-vms")
            .env("AH_SANDBOX_CLOUD_VM_POLL_SECS", "1")
            .env("AH_SANDBOX_CLOUD_VM_CONFIRM_TIMEOUT_SECS", "15")
            .env("AH_RECONCILE_INTERVAL_SECS", "1")
            .env("AH_RECONCILE_QUARANTINE_MIN_AGE_SECS", "2")
            // The production AWS adapter, pointed at the fake.
            .env("AWS_EC2_ENDPOINT", &self.ec2_endpoint)
            .env("AWS_ACCESS_KEY_ID", "TESTAH6")
            .env("AWS_SECRET_ACCESS_KEY", "test")
            .env("AWS_REGION", "us-east-1");
        for k in [
            "AH_REMOTE_SERVER",
            "AH_REST_BASE_URL",
            "AH_SANDBOX_VIA_DAEMON",
            "AWS_SESSION_TOKEN",
            "AWS_PROFILE",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "http_proxy",
            "https_proxy",
            "ALL_PROXY",
            "GOOGLE_CLOUD_PROJECT",
            "GCP_PROJECT",
            "AZURE_SUBSCRIPTION_ID",
            "OCI_TENANCY_OCID",
            "HCLOUD_TOKEN",
            "DIGITALOCEAN_TOKEN",
            "OS_AUTH_URL",
            "NOMAD_ADDR",
            "KUBECONFIG",
        ] {
            cmd.env_remove(k);
        }
        cmd
    }

    /// Start the controller and wait until its REST endpoint answers.
    async fn start(&mut self) {
        let _ = std::fs::remove_file(self.pid_file());
        let log = self.log.try_clone().unwrap();
        let child = self
            .ah()
            .args(["server", "start"])
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        self.note(format!("controller started, pid {}", child.id()));
        self.child = Some(child);
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            if let Some(base) = self.base() {
                if let Ok(r) = self.client.get(format!("{base}/api/v1/sandbox-jobs")).send().await {
                    if r.status().is_success() {
                        return;
                    }
                }
            }
            if let Some(Ok(Some(st))) = self.child.as_mut().map(|c| c.try_wait()) {
                self.fail(format!("controller exited during start: {st}"));
            }
            if Instant::now() > deadline {
                self.fail("controller did not become ready");
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// SIGKILL: no shutdown hook, Drop, or teardown runs.
    fn kill(&mut self) {
        if let Some(mut c) = self.child.take() {
            let pid = c.id();
            // SAFETY: plain syscall on the process this test started.
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            let _ = c.wait();
            self.note(format!("controller {pid} SIGKILLed"));
        }
    }

    fn base(&self) -> Option<String> {
        let raw = std::fs::read_to_string(self.pid_file()).ok()?;
        let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
        let port = v["rest"]["port"].as_u64()?;
        let host = v["rest"]["host"].as_str().unwrap_or("127.0.0.1").to_string();
        Some(format!("http://{host}:{port}"))
    }

    fn request(&self, name: &str, ttl: u64) -> CreateSandboxJobRequest {
        CreateSandboxJobRequest {
            name: name.into(),
            substrate: SandboxSubstrate::CloudVm,
            command: vec!["bash".into(), "-s".into()],
            stdin: Some("echo payload-ran\n".into()),
            env: BTreeMap::from([("JOB_SECRET".to_string(), "s3cr3t".to_string())]),
            labels: BTreeMap::from([("pool".to_string(), "p-ah6".to_string())]),
            ttl_seconds: Some(ttl),
            flavor: Some("m6i.large".into()),
            ..Default::default()
        }
    }

    async fn post(&mut self, req: &CreateSandboxJobRequest) -> (u16, serde_json::Value) {
        let base = self.base().unwrap_or_else(|| self.fail("no REST base"));
        let resp = self
            .client
            .post(format!("{base}/api/v1/sandbox-jobs"))
            .json(req)
            .send()
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let body: serde_json::Value = resp.json().await.unwrap_or_default();
        self.note(format!("POST {} -> {status} {body}", req.name));
        (status, body)
    }

    async fn get(&mut self, key: &str) -> (u16, serde_json::Value) {
        let base = self.base().unwrap_or_else(|| self.fail("no REST base"));
        let resp = self
            .client
            .get(format!("{base}/api/v1/sandbox-jobs/{key}"))
            .send()
            .await
            .unwrap();
        (
            resp.status().as_u16(),
            resp.json().await.unwrap_or_default(),
        )
    }

    async fn delete(&mut self, key: &str) -> u16 {
        let base = self.base().unwrap_or_else(|| self.fail("no REST base"));
        let s = self
            .client
            .delete(format!("{base}/api/v1/sandbox-jobs/{key}"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16();
        self.note(format!("DELETE {key} -> {s}"));
        s
    }

    async fn wait_state(&mut self, name: &str, pred: impl Fn(&SandboxJob) -> bool) -> SandboxJob {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let (s, body) = self.get(name).await;
            if s == 200 {
                let job: SandboxJob = serde_json::from_value(body).unwrap();
                if pred(&job) {
                    self.note(format!("job {name}: {job:?}"));
                    return job;
                }
            }
            if Instant::now() > deadline {
                self.fail(format!("job {name} never reached the expected state"));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// `ah gc cloud-vms` (the independent expiry reaper), run as its own process.
    fn gc_cloud_vms(&mut self, apply: bool) -> (i32, serde_json::Value) {
        let mut args = vec!["gc", "cloud-vms", "--grace-seconds", "0", "--json"];
        if apply {
            args.push("--apply");
        }
        let out = self.ah().args(&args).reliable_output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        self.note(format!(
            "$ ah {}\n-- exit {:?}\n{stdout}\n-- stderr:\n{}",
            args.join(" "),
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        ));
        let report = serde_json::from_str(&stdout).unwrap_or_default();
        (out.status.code().unwrap_or(-1), report)
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Launch a job while RunInstances is held, wait until the cloud created the
/// instance, then SIGKILL the controller: the provider accepted the create but
/// the controller never learned the instance id. Returns the instance id.
async fn strand_mid_provision(c: &mut Controller, ec2: &FakeEc2, name: &str, ttl: u64) -> String {
    ec2.set_hold(true);
    let req = c.request(name, ttl);
    let base = c.base().unwrap();
    let client = c.client.clone();
    let inflight = tokio::spawn(async move {
        client.post(format!("{base}/api/v1/sandbox-jobs")).json(&req).send().await
    });
    let deployment = c.deployment.clone();
    let created = ec2.wait_until(Duration::from_secs(60), |s| {
        s.instances
            .values()
            .any(|i| i.tags.get("ah-owner") == Some(&deployment) && i.state != "terminated")
    });
    if !created {
        c.fail("the provider never received the create");
    }
    c.kill();
    ec2.set_hold(false);
    let _ = inflight.await;
    let live = ec2.live_for(&c.deployment);
    if live.len() != 1 {
        c.fail(format!(
            "expected exactly one stranded instance, got {live:?}"
        ));
    }
    let (id, inst) = live.into_iter().next().unwrap();
    c.note(format!("stranded instance {id}: {inst:?}"));
    id
}

fn assert_tags(c: &mut Controller, inst: &Instance) {
    for k in [
        "ah-owner",
        "ah-lease-id",
        "ah-job-id",
        "ah-server-id",
        "ah-expires-at",
    ] {
        if !inst.tags.contains_key(k) {
            c.fail(format!("instance lacks the {k} tag: {:?}", inst.tags));
        }
    }
    if inst.tags["ah-lease-id"] != inst.tags["ah-job-id"] {
        c.fail("lease id must equal the job id");
    }
    if !inst.terminate_on_shutdown {
        c.fail("instance was not launched with terminate-on-guest-shutdown");
    }
}

// ===========================================================================
// The gate.
// ===========================================================================

/// Normal lifecycle (R1–R3, R7): tags + TTL + cleanup token on every instance;
/// the payload is the caller's command; a guest power-off ends the job and the
/// instance; DELETE terminates and is idempotent; a second launch with the
/// same name never double-creates.
#[tokio::test(flavor = "multi_thread")]
async fn t_ah_cloud_no_leak_normal_lifecycle() {
    let ec2 = FakeEc2::start();
    let foreign = ec2.add_foreign();
    let mut c = Controller::new("normal_lifecycle", &ec2);
    c.start().await;

    // --- exits by itself -------------------------------------------------------
    let req = c.request("job-exits", 3600);
    let (s, body) = c.post(&req).await;
    if s != 201 || body["state"] != "running" {
        c.fail(format!("launch: {s} {body}"));
    }
    if !body["cleanupToken"].as_str().unwrap_or("").starts_with("cloud-vm.v1.") {
        c.fail(format!("no cloud-vm cleanup token: {body}"));
    }
    let live = ec2.live_for(&c.deployment);
    let (id, inst) = live.first().cloned().unwrap_or_else(|| c.fail("no instance"));
    assert_tags(&mut c, &inst);
    if inst.tags["ah-job-id"] != body["id"].as_str().unwrap() || inst.tags["pool"] != "p-ah6" {
        c.fail(format!("tags do not identify the job: {:?}", inst.tags));
    }
    if inst.instance_type != "m6i.large" {
        c.fail(format!("flavor not honoured: {}", inst.instance_type));
    }
    for needle in [
        "shutdown -P +60",
        "export JOB_SECRET='s3cr3t'",
        "exec 'bash' '-s'",
        "poweroff",
    ] {
        if !inst.user_data.contains(needle) {
            c.fail(format!("user data lacks {needle:?}:\n{}", inst.user_data));
        }
    }
    // A running job's lease must be renewed, not reaped: the reconciler runs
    // every second, and a sandbox-job lease has no enrolled executor, so only
    // the job ledger can vouch for it.
    tokio::time::sleep(Duration::from_secs(4)).await;
    if !ec2.live().iter().any(|(i, _)| *i == id) {
        c.fail("the reconciler reaped a running job's instance");
    }
    if c.get("job-exits").await.1["state"] != "running" {
        c.fail("job is no longer running before its guest powered off");
    }
    ec2.guest_power_off(&id);
    let job = c.wait_state("job-exits", |j| j.state == SandboxJobState::Exited).await;
    if job.termination_reason != Some(SandboxTerminationReason::Completed) {
        c.fail(format!("unexpected termination: {job:?}"));
    }

    // --- destroyed by the caller ----------------------------------------------
    let (s, body) = c.post(&c.request("job-deleted", 3600)).await;
    if s != 201 {
        c.fail(format!("launch 2: {s} {body}"));
    }
    if c.post(&c.request("job-deleted", 3600)).await.0 != 409 {
        c.fail("a duplicate name must be refused, never double-created");
    }
    if c.delete("job-deleted").await != 200 || c.delete("job-deleted").await != 200 {
        c.fail("DELETE must succeed and be idempotent");
    }
    if !ec2.live_for(&c.deployment).is_empty() {
        c.fail(format!("instances left: {:?}", ec2.live_for(&c.deployment)));
    }
    let creates = ec2.with(|s| s.run_instances_calls);
    if creates != 2 {
        c.fail(format!("expected 2 creates, saw {creates}"));
    }
    if !ec2.live().iter().any(|(i, _)| *i == foreign) {
        c.fail("a foreign instance was touched");
    }
}

/// The central case: the controller is SIGKILLed after the cloud created the
/// instance but before the controller learned its id. A restarted controller
/// reclaims it (R4: resume-or-free chooses FREE; the lease + tags find it).
#[tokio::test(flavor = "multi_thread")]
async fn t_ah_cloud_no_leak_controller_killed_mid_provision() {
    let ec2 = FakeEc2::start();
    let foreign = ec2.add_foreign();
    let mut c = Controller::new("killed_mid_provision", &ec2);
    c.start().await;
    let id = strand_mid_provision(&mut c, &ec2, "job-killed", 3600).await;
    let inst = ec2.live().into_iter().find(|(i, _)| *i == id).unwrap().1;
    assert_tags(&mut c, &inst);

    c.start().await;
    let reclaimed = ec2.wait_until(Duration::from_secs(60), |s| {
        s.instances.get(&id).is_some_and(|i| i.state == "terminated")
    });
    if !reclaimed {
        c.fail(format!(
            "stranded instance {id} was not reclaimed after restart"
        ));
    }
    let job = c.wait_state("job-killed", |j| j.state == SandboxJobState::Destroyed).await;
    if job.termination_reason != Some(SandboxTerminationReason::ServerRestart) {
        c.fail(format!("expected serverRestart, got {job:?}"));
    }
    if !ec2.live().iter().any(|(i, _)| *i == foreign) {
        c.fail("a foreign instance was touched");
    }
}

/// The controller is killed mid-provision AND comes back with no memory of
/// the job: its ledger and lease DB are gone. The reconciler finds the
/// instance by its `ah-owner` tag, quarantines it (never deletes on first
/// sight) and terminates it after >= 2 scans and the minimum age (R5).
#[tokio::test(flavor = "multi_thread")]
async fn t_ah_cloud_no_leak_state_lost_quarantine_reclaims() {
    let ec2 = FakeEc2::start();
    let foreign = ec2.add_foreign();
    let mut c = Controller::new("state_lost", &ec2);
    c.start().await;
    let id = strand_mid_provision(&mut c, &ec2, "job-amnesia", 3600).await;

    let _ = std::fs::remove_dir_all(c.ledger_dir());
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", c.db_path().display()));
    }
    c.note("ledger and lease DB deleted");

    let restarted = Instant::now();
    c.start().await;
    let reclaimed = ec2.wait_until(Duration::from_secs(90), |s| {
        s.instances.get(&id).is_some_and(|i| i.state == "terminated")
    });
    if !reclaimed {
        c.fail(format!("instance {id} with no record was not reclaimed"));
    }
    // Quarantine, not delete-on-sight: the terminate must follow at least two
    // reconciler scans by the restarted controller, and come at least the
    // minimum age (2 s) after the first of them. The quarantine records
    // `first_seen_at` with one-second resolution, so the age it computes can
    // run up to 1 s ahead of wall time: allow that slack, no more.
    let (scans, terminated_at) = ec2.with(|s| {
        let t = s.terminate_log.iter().find(|(_, v)| *v == id).map(|(t, _)| *t);
        let scans: Vec<Instant> = s
            .owner_scans
            .iter()
            .copied()
            .filter(|at| *at >= restarted && t.is_none_or(|t| *at <= t))
            .collect();
        (scans, t)
    });
    let terminated_at = terminated_at.unwrap_or_else(|| c.fail("no TerminateInstances recorded"));
    c.note(format!("{} scans before the terminate", scans.len()));
    if scans.len() < 2 || terminated_at.duration_since(scans[0]) < Duration::from_secs(1) {
        c.fail(format!(
            "the unknown instance was deleted before quarantine completed ({} scans, {:?} after the first)",
            scans.len(),
            scans.first().map(|f| terminated_at.duration_since(*f))
        ));
    }
    if !ec2.live().iter().any(|(i, _)| *i == foreign) {
        c.fail("a foreign instance was touched");
    }
}

/// The controller is killed and NEVER comes back. The independent expiry
/// reaper (`ah gc cloud-vms`, no ledger, no lease DB, no server) terminates the
/// instance once it is past `ah-expires-at` (R6), and previews before that.
#[tokio::test(flavor = "multi_thread")]
async fn t_ah_cloud_no_leak_controller_never_returns() {
    let ec2 = FakeEc2::start();
    let foreign = ec2.add_foreign();
    let mut c = Controller::new("never_returns", &ec2);
    c.start().await;
    let id = strand_mid_provision(&mut c, &ec2, "job-orphan", 45).await;
    let expires_at: i64 = ec2
        .live()
        .into_iter()
        .find(|(i, _)| *i == id)
        .and_then(|(_, inst)| inst.tags.get("ah-expires-at")?.parse().ok())
        .unwrap_or_else(|| c.fail("no ah-expires-at tag"));

    // Before expiry: nothing to reap.
    let (code, report) = c.gc_cloud_vms(true);
    if chrono::Utc::now().timestamp() < expires_at
        && (code != 0 || report["expired"].as_array().is_some_and(|a| !a.is_empty()))
    {
        c.fail(format!("reaper acted before expiry: {code} {report}"));
    }
    while chrono::Utc::now().timestamp() <= expires_at {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    // Preview: reports, terminates nothing, exits 3 (divergence).
    let (code, report) = c.gc_cloud_vms(false);
    if code != 3 || report["expired"][0]["vmId"] != id.as_str() {
        c.fail(format!("preview: {code} {report}"));
    }
    if !ec2.live().iter().any(|(i, _)| *i == id) {
        c.fail("preview must not terminate");
    }
    let (code, report) = c.gc_cloud_vms(true);
    if code != 0 || report["expired"][0]["terminated"] != true {
        c.fail(format!("apply: {code} {report}"));
    }
    if !ec2.live_for(&c.deployment).is_empty() {
        c.fail(format!("instances left: {:?}", ec2.live_for(&c.deployment)));
    }
    if !ec2.live().iter().any(|(i, _)| *i == foreign) {
        c.fail("the reaper touched an instance without AH tags");
    }
}
