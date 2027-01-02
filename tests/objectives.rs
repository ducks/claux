//! Separate CLI processes, detached workers, real native edits and sandbox checks.
#![cfg(target_os = "linux")]
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::{Command, Output},
    time::{Duration, Instant},
};

fn finding(id: usize) -> Value {
    json!({"criterion":id,"disposition":"satisfied","observation":"Both versions inspected","checks":[1],"limitations":"fixture only"})
}

struct Fixture {
    home: tempfile::TempDir,
    listener: TcpListener,
}

impl Fixture {
    fn new(before: &str, check: &str, allow: bool) -> Self {
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().join("repo");
        fs::create_dir(&repo).unwrap();
        fs::write(repo.join("README.md"), before).unwrap();
        fs::write(repo.join("other"), "untouched").unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["add", "."],
            vec![
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-qm",
                "base",
            ],
        ] {
            assert!(Command::new("git")
                .current_dir(&repo)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let rules = if allow {
            format!("['Bash({check})']")
        } else {
            "[]".into()
        };
        fs::write(
            home.path().join("config.toml"),
            format!(
                r#"
default_model="maker"
permission_mode="accept-edits"
[permissions]
allow={rules}
[providers.first]
type="openai"
base_url="{url}"
api_key_env="FIXTURE_KEY"
[providers.second]
type="openai"
base_url="{url}"
api_key_env="FIXTURE_KEY"
[model_profiles.maker]
provider="first"
model="model-one"
context_window=32000
[model_profiles.reviewer]
provider="second"
model="model-two"
context_window=32000
"#
            ),
        )
        .unwrap();
        fs::write(
            home.path().join("plan.toml"),
            format!("criteria=['Explain what is stored']\nchecks=['{check}']"),
        )
        .unwrap();
        Self { home, listener }
    }
    fn run(&self, args: &[&str]) -> Output {
        let home = self.home.path();
        Command::new(env!("CARGO_BIN_EXE_claux"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .current_dir(home.join("repo"))
            .env("HOME", home)
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("FIXTURE_KEY", "local-fixture-secret")
            .args(["--config", "../config.toml", "task"])
            .args(args)
            .output()
            .unwrap()
    }
    fn call(&self, args: &[&str]) -> Value {
        let result = self.run(&[&["objective"][..], args].concat());
        assert!(
            result.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice(&result.stdout).unwrap()
    }
    fn start(&self) -> String {
        self.call(&[
            "start",
            "Correct the export privacy paragraph",
            "--file",
            "README.md",
            "--acceptance",
            "../plan.toml",
            "--verifier",
            "reviewer",
            "--timeout",
            "20",
        ])["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    fn settled(&self, id: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let status = self.call(&["status", id]);
            if !matches!(status["state"].as_str(), Some("implementing" | "verifying")) {
                return status;
            }
            assert!(Instant::now() < deadline, "{status}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    fn reply(&self, tool: &str, args: Value) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut socket = loop {
            if let Ok((stream, _)) = self.listener.accept() {
                break stream;
            }
            assert!(
                Instant::now() < deadline,
                "No request for {tool}. Inspect worker state."
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&socket);
        let mut len = 0;
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                len = v.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; len];
        reader.read_exact(&mut body).unwrap();
        let request: Value = serde_json::from_slice(&body).unwrap();
        let delta = json!({"role":"assistant","tool_calls":[{"index":0,"id":tool,"type":"function","function":{"name":tool,"arguments":args.to_string()}}]});
        let payload = format!(
            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({"id":"fixture","choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
            json!({"id":"fixture","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":10,"completion_tokens":2}})
        );
        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",payload.len(),payload).unwrap();
        request
    }
    fn report(&self, summary: &str) -> Value {
        self.reply(
            "TaskReport",
            json!({"state":"ready_for_review","summary":summary}),
        )
    }
    fn implement(&self, id: &str, after: &str) -> Value {
        let first = self.reply("Write", json!({"file_path":"README.md","content":after}));
        assert_eq!(first["model"], "model-one");
        assert!(!first["tools"].to_string().contains("\"Bash\""));
        let req = self.report("maker-private-claim");
        let status = self.settled(id);
        assert_eq!(status["state"], "awaiting_verification", "{status} {req}");
        assert_eq!(status["verification"]["inputs"], json!([]));
        assert!(!self.run(&["send", id, "repeat"]).status.success());
        status
    }
    fn resume(&self, id: &str, status: &Value) {
        let hash = status["implementation"]["candidate"]["content_id"]
            .as_str()
            .unwrap();
        assert!(!self
            .run(&["objective", "resume", id, "--candidate", "wrong"])
            .status
            .success());
        self.call(&["resume", id, "--candidate", hash]);
        assert!(!self
            .run(&["objective", "resume", id, "--candidate", hash])
            .status
            .success());
    }
    fn read_pair(&self) -> Value {
        let request = self.reply(
            "Read",
            json!({"file_path":"README.md","artifact":"baseline"}),
        );
        let baseline = self.reply(
            "Read",
            json!({"file_path":"README.md","artifact":"candidate"}),
        );
        assert!(baseline["messages"].to_string().contains("before"));
        request
    }
    fn findings(&self, items: Value) -> Value {
        self.reply(
            "TaskReport",
            json!({"state":"ready_for_review","summary":"Independent inspection","findings":items}),
        )
    }
    fn ready(&self) -> Value {
        let id = self.start();
        let state = self.implement(&id, "private");
        self.resume(&id, &state);
        let result = self.verify(&id);
        assert_eq!(result["state"], "awaiting_human_review", "{result}");
        result
    }
    fn decision(&self, view: &Value, action: &str) -> Output {
        self.run(&[
            "objective",
            action,
            view["id"].as_str().unwrap(),
            "--candidate",
            view["candidate_id"].as_str().unwrap_or("missing"),
            "--evidence",
            view["evidence_id"].as_str().unwrap_or("missing"),
            "--reason",
            "inspected fixture",
        ])
    }
    fn verify(&self, id: &str) -> Value {
        let request = self.read_pair();
        assert_eq!(request["model"], "model-two");
        let text = request["messages"].to_string();
        assert!(!text.contains("maker-private-claim"));
        assert!(text.contains("Correct the export privacy paragraph"));
        assert!(text.contains("Explain what is stored"));
        assert_eq!(request["tools"].as_array().unwrap().len(), 2);
        let seen = self.findings(json!([finding(1)]));
        assert!(seen["messages"].to_string().contains("private"), "{seen}");
        self.settled(id)
    }
}

#[test]
fn fresh_review_checks_and_missing_evidence() {
    let fx = Fixture::new("before", "grep -q private README.md", true);
    let id = fx.start();
    let state = fx.implement(&id, "private");
    assert_ne!(
        state["implementation"]["session"],
        state["verification"]["session"]
    );
    assert_ne!(state["implementation"]["cwd"], state["verification"]["cwd"]);
    assert_eq!(
        fs::read_to_string(fx.home.path().join("repo/README.md")).unwrap(),
        "before"
    );
    fx.resume(&id, &state);
    let result = fx.verify(&id);
    assert_eq!(result["state"], "awaiting_human_review", "{result}");
    assert_eq!(result["human_accepted"], false);
    let verify = &result["verification"];
    assert_eq!(verify["evidence"]["checks"][0]["exit_code"], 0);
    let artifact = std::path::Path::new(verify["artifacts"].as_str().unwrap()).join(
        verify["evidence"]["checks"][0]["artifact"]
            .as_str()
            .unwrap(),
    );
    fs::write(&artifact, r#""substituted""#).unwrap();
    assert_eq!(fx.call(&["status", &id])["state"], "inconclusive");
    fs::remove_file(artifact).unwrap();
    assert_eq!(fx.call(&["status", &id])["state"], "inconclusive");
}

#[test]
fn failure_or_permission_denial_overrides_claim() {
    for (allow, expected) in [(true, "verification_failed"), (false, "blocked")] {
        let fx = Fixture::new("before", "grep -q absent README.md", allow);
        let id = fx.start();
        let state = fx.implement(&id, "private");
        fx.resume(&id, &state);
        let result = fx.verify(&id);
        assert_eq!(result["state"], expected, "{result}");
    }
}

#[test]
fn changed_candidate_and_blind_review_cannot_pass() {
    let fx = Fixture::new("before", "grep -q private README.md", true);
    let id = fx.start();
    let state = fx.implement(&id, "private");
    let file =
        std::path::Path::new(state["implementation"]["cwd"].as_str().unwrap()).join("README.md");
    fs::remove_file(&file).unwrap();
    assert_eq!(fx.call(&["status", &id])["state"], "implementation_stopped");
    fs::write(&file, "private").unwrap();
    fx.resume(&id, &state);
    fx.report("looks good");
    let result = fx.settled(&id);
    assert_eq!(result["state"], "inconclusive", "{result}");
    assert_eq!(
        result["verification"]["evidence"]["status"],
        "missing_inspection"
    );
}

#[test]
fn empty_read_cannot_substitute_for_candidate_inspection() {
    let fx = Fixture::new("before", "grep -q private README.md", true);
    let id = fx.start();
    let state = fx.implement(&id, "private");
    fx.resume(&id, &state);
    fx.reply(
        "Read",
        json!({"file_path":"README.md","artifact":"baseline"}),
    );
    fx.reply(
        "Read",
        json!({"file_path":"README.md","artifact":"candidate","limit":0}),
    );
    fx.findings(json!([finding(1)]));
    let result = fx.settled(&id);
    assert_eq!(result["state"], "inconclusive");
    let evidence = &result["verification"]["evidence"];
    assert_eq!(
        evidence["missing_reads"],
        json!([{"artifact":"candidate","file":"README.md"}])
    );
    assert_eq!(evidence["checks"][0]["status"], "not_executed");
    assert!(!fx.decision(&result, "accept").status.success());
}

#[test]
fn failed_implementation_scope_and_cancel_are_terminal() {
    let fx = Fixture::new("before", "false", true);
    let id = fx.start();
    fx.reply("Write", json!({"file_path":"other","content":"forbidden"}));
    let req = fx.reply(
        "TaskReport",
        json!({"state":"failed","summary":"could not edit"}),
    );
    assert!(req["messages"]
        .to_string()
        .contains("Outside objective edit scope"));
    let result = fx.settled(&id);
    assert_eq!(result["state"], "implementation_stopped");
    let id = fx.start();
    let result = fx.call(&["cancel", &id]);
    assert!(!result["can_authorize_verification"].as_bool().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    while fx.call(&["status", &id])["implementation"]["status"] != "cancelled" {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn unavailable_verifier_keeps_candidate_and_does_not_retry() {
    let fx = Fixture::new("before", "false", false);
    let id = fx.start();
    let state = fx.implement(&id, "private");
    let config = fx.home.path().join("config.toml");
    let original = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        original.replace("[model_profiles.reviewer]", "[model_profiles.removed]"),
    )
    .unwrap();
    fx.resume(&id, &state);
    let stopped = fx.settled(&id);
    assert_eq!(stopped["state"], "verification_stopped", "{stopped}");
    assert_eq!(stopped["verification"]["failure_step"], "provider_binding");
    assert_eq!(
        stopped["implementation"]["candidate"],
        state["implementation"]["candidate"]
    );
    fs::write(config, original).unwrap();
    assert!(!fx
        .run(&["retry", state["verification"]["id"].as_str().unwrap()])
        .status
        .success());
    assert_eq!(fx.call(&["status", &id])["state"], "verification_stopped");
}

#[test]
fn approval_request_and_interrupted_handoff_require_operator_review() {
    let fx = Fixture::new("before", "false", false);
    let id = fx.start();
    fx.reply(
        "TaskReport",
        json!({"state":"needs_input","summary":"Cannot proceed","question":"Which format?"}),
    );
    assert_eq!(fx.settled(&id)["state"], "needs_input");
    let id = fx.start();
    let state = fx.implement(&id, "private");
    let workspace = std::path::Path::new(state["verification"]["cwd"].as_str().unwrap());
    // Coordinator died after creating the destination and before dispatch.
    fs::create_dir(workspace).unwrap();
    let status = fx.call(&["status", &id]);
    assert_eq!(status["verification"]["stage"], "interrupted");
    assert_eq!(status["can_authorize_verification"], false);
    assert_eq!(status["verification"]["inputs"], json!([]));
}

fn path(value: &Value) -> &std::path::Path {
    std::path::Path::new(value.as_str().unwrap())
}

#[test]
fn multi_file_regression_review_and_exact_acceptance() {
    let fx = Fixture::new("before", "grep -qx private README.md", true);
    let config = fx.home.path().join("config.toml");
    let mut settings = fs::read_to_string(&config).unwrap();
    settings = settings.replace("allow=[", "allow=['Bash(sh other)',");
    fs::write(config, settings).unwrap();
    fs::write(
        fx.home.path().join("plan.toml"),
        r#"
criteria=["Explain what is stored","Supply executable regression coverage"]
checks=[
 {command="grep -qx private README.md",target="baseline",expected_exit=1},
 {command="grep -qx private README.md",target="candidate"},
 {command="sh other",target="candidate"}
]
"#,
    )
    .unwrap();
    let started = fx.call(&[
        "start",
        "Correct the export privacy paragraph",
        "--file",
        "README.md",
        "--file",
        "other",
        "--acceptance",
        "../plan.toml",
        "--verifier",
        "reviewer",
    ]);
    let id = started["id"].as_str().unwrap();
    fx.reply(
        "Write",
        json!({"file_path":"other","content":"grep -qx private README.md\n"}),
    );
    let state = fx.implement(id, "private");
    assert!(!fx.decision(&state, "accept").status.success());
    let original = fx.home.path().join("repo/README.md");
    fs::write(&original, "later operator edit").unwrap();
    fx.resume(id, &state);
    assert!(!fx.decision(&state, "accept").status.success());
    let first = fx.read_pair();
    assert!(!first["messages"]
        .to_string()
        .contains("maker-private-claim"));
    assert_eq!(first["tools"].as_array().unwrap().len(), 2);
    for artifact in ["baseline", "candidate"] {
        fx.reply("Read", json!({"file_path":"other","artifact":artifact}));
    }
    fx.reply(
        "Write",
        json!({"file_path":"README.md","content":"forbidden repair"}),
    );
    let mut a = finding(1);
    a["checks"] = json!([1, 2]);
    let mut b = finding(2);
    b["checks"] = json!([3]);
    let request = fx.findings(json!([a, b]));
    assert!(request["messages"].to_string().contains("Unknown tool"));
    let result = fx.settled(id);
    assert_eq!(result["state"], "awaiting_human_review", "{result}");
    let evidence = &result["verification"]["evidence"];
    let checks = evidence["checks"].as_array().unwrap();
    let reads = evidence["reads"].as_array().unwrap();
    assert_eq!(reads.len(), 4);
    for (file, pair) in ["README.md", "other"]
        .into_iter()
        .zip(reads.as_chunks::<2>().0)
    {
        for (artifact, read) in ["baseline", "candidate"].into_iter().zip(pair) {
            assert_eq!(read["file"], file);
            assert_eq!(read["artifact"], artifact);
            assert!(read["output_bytes"].as_u64().unwrap() > 0);
        }
    }
    assert_eq!(checks[0]["classification"], "expected_failure");
    assert_eq!(checks[1]["classification"], "expected_success");
    assert_eq!(checks[2]["exit_code"], 0);
    assert_eq!(checks[0]["content_id"], result["request"]["baseline_id"]);
    assert_ne!(checks[0]["content_id"], result["candidate_id"]);
    assert_eq!(checks[1]["content_id"], result["candidate_id"]);
    assert_eq!(evidence["findings"].as_array().unwrap().len(), 2);
    // Equivalent direct controls use only the fixed commands and generated
    // fixture above. No plan supplied by a user is evaluated by this test.
    let control_start = Instant::now();
    for (root, command, code) in [
        (
            path(&result["baseline_path"]),
            "grep -qx private README.md",
            1,
        ),
        (
            path(&result["implementation"]["cwd"]),
            "grep -qx private README.md",
            0,
        ),
        (path(&result["implementation"]["cwd"]), "sh other", 0),
    ] {
        assert_eq!(
            Command::new("sh")
                .current_dir(root)
                .args(["-c", command])
                .status()
                .unwrap()
                .code(),
            Some(code)
        );
    }
    println!(
        "direct checks ms={} retained bytes={} maker={} review={} checks={:?}",
        control_start.elapsed().as_millis(),
        result["artifact_bytes"],
        result["implementation"]["duration_ms"],
        result["verification"]["duration_ms"],
        checks.iter().map(|c| &c["duration_ms"]).collect::<Vec<_>>()
    );
    for role in ["implementation", "verification"] {
        println!("{role} {}", result[role]["usage"]);
    }
    let decision = fx.decision(&result, "accept");
    assert!(
        decision.status.success(),
        "{}",
        String::from_utf8_lossy(&decision.stderr)
    );
    let review = fx.call(&["review", id]);
    assert_eq!(review["human_accepted"], true);
    assert_eq!(review["decision"]["evidence_id"], result["evidence_id"]);
    assert_eq!(fs::read_to_string(original).unwrap(), "later operator edit");
    assert!(!fx.decision(&result, "reject").status.success());
    assert!(!fx
        .run(&[
            "objective",
            "resume",
            id,
            "--candidate",
            result["candidate_id"].as_str().unwrap()
        ])
        .status
        .success());
    fs::write(
        path(&result["implementation"]["cwd"]).join("other"),
        "drift",
    )
    .unwrap();
    let stale = fx.call(&["review", id]);
    assert_eq!(stale["state"], "stale");
    assert_eq!(stale["human_accepted"], false);
    assert_eq!(stale["decision"]["decision"], "accepted");
}

#[test]
fn reject_ambiguous_duplicate_link_directory_and_special_scope() {
    let fx = Fixture::new("before", "true", true);
    let repo = fx.home.path().join("repo");
    let bad = |file: &str| {
        assert!(
            !fx.run(&[
                "objective",
                "start",
                "change",
                "--file",
                "README.md",
                "--file",
                file,
                "--acceptance",
                "../plan.toml"
            ])
            .status
            .success(),
            "{file}"
        )
    };
    for file in [
        "README.md",
        "../README.md",
        "/etc/passwd",
        "./README.md",
        "missing",
    ] {
        bad(file);
    }
    fs::create_dir(repo.join("dir")).unwrap();
    fs::write(repo.join("dir/file"), "a").unwrap();
    std::os::unix::fs::symlink("dir", repo.join("link")).unwrap();
    for args in [
        vec!["add", "."],
        vec![
            "-c",
            "user.name=x",
            "-c",
            "user.email=x@example.invalid",
            "commit",
            "-qm",
            "link",
        ],
    ] {
        assert!(Command::new("git")
            .current_dir(&repo)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    for file in ["dir", "link", "link/file"] {
        bad(file);
    }
}

#[test]
fn drift_in_inputs_outputs_and_checkout_blocks_decisions() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new("before", "grep -q private README.md", true);
    let result = fx.ready();
    let id = result["id"].as_str().unwrap();
    let reject_stale = || {
        assert!(!fx.decision(&result, "accept").status.success());
        assert_ne!(fx.call(&["status", id])["can_accept"], true);
    };
    for key in ["candidate_id", "evidence_id"] {
        let mut wrong = result.clone();
        wrong[key] = json!("different");
        assert!(!fx.decision(&wrong, "accept").status.success());
    }
    let cwd = path(&result["implementation"]["cwd"]);
    let file = cwd.join("README.md");
    fs::write(&file, "changed").unwrap();
    reject_stale();
    fs::write(&file, "private").unwrap();
    let mode = file.metadata().unwrap().permissions().mode();
    fs::set_permissions(&file, fs::Permissions::from_mode(mode ^ 0o100)).unwrap();
    reject_stale();
    fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
    let extra = cwd.join(".ignored");
    fs::write(&extra, "new file").unwrap();
    reject_stale();
    fs::remove_file(extra).unwrap();
    let baseline = path(&result["baseline_path"]).join("README.md");
    fs::write(&baseline, "substitution").unwrap();
    reject_stale();
    fs::remove_file(&baseline).unwrap();
    reject_stale();
    fs::write(baseline, "before").unwrap();
    let maker = path(&result["implementation"]["artifacts"]);
    let verifier = path(&result["verification"]["artifacts"]);
    for (file, pointer) in [
        (maker.join("objective.json"), "/acceptance/criteria/0"),
        (maker.join("objective.json"), "/objective"),
        (maker.join("objective.json"), "/files/0"),
        (maker.join("objective.json"), "/checks/0/command"),
        (verifier.join("result.json"), "/verification/candidate"),
        (verifier.join("task.json"), "/binding/provider"),
        (maker.join("authorization.json"), "/candidate"),
    ] {
        let bytes = fs::read(&file).unwrap();
        let mut edited: Value = serde_json::from_slice(&bytes).unwrap();
        *edited.pointer_mut(pointer).unwrap() = json!("unrelated");
        fs::write(&file, edited.to_string()).unwrap();
        reject_stale();
        fs::write(file, bytes).unwrap();
    }
    assert_eq!(fx.call(&["status", id])["can_accept"], true);
    fs::remove_file(
        verifier.join(
            result["verification"]["evidence"]["checks"][0]["artifact"]
                .as_str()
                .unwrap(),
        ),
    )
    .unwrap();
    reject_stale();
}

#[test]
fn legacy_pass_without_inspection_receipts_is_historical_only() {
    use sha2::{Digest, Sha256};

    let fx = Fixture::new("before", "grep -q private README.md", true);
    let view = fx.ready();
    let id = view["id"].as_str().unwrap();
    let dir = path(&view["verification"]["artifacts"]);
    let mut result: Value =
        serde_json::from_slice(&fs::read(dir.join("result.json")).unwrap()).unwrap();
    let input = result["input_id"].as_str().unwrap().to_owned();
    result["verification"]
        .as_object_mut()
        .unwrap()
        .remove("reads")
        .unwrap();
    // Recreate an internally consistent older receipt, including both copies
    // and the original hash format. A digest mismatch would mask the regression.
    let bytes = serde_json::to_vec(&result).unwrap();
    let digest = format!("{:x}", Sha256::digest(&bytes));
    fs::write(dir.join("result.json"), &bytes).unwrap();
    fs::write(dir.join(format!("result-{input}.json")), &bytes).unwrap();
    fs::write(dir.join("result-id.json"), json!(digest).to_string()).unwrap();

    let current = fx.call(&["review", id]);
    assert_eq!(current["verification"]["evidence"]["status"], "passed");
    assert_eq!(current["state"], "inconclusive");
    assert_eq!(current["can_accept"], false);
    assert!(current["evidence_id"].is_null());
    assert!(!fx.decision(&view, "accept").status.success());
}

#[test]
fn disagreement_and_missing_coverage_are_reviewable_but_never_accepted() {
    let fx = Fixture::new("before", "grep -q private README.md", true);
    let mut disputed = finding(1);
    disputed["disposition"] = json!("partial");
    for items in [
        json!([]),
        json!([finding(2)]),
        json!([finding(1), disputed]),
        json!([disputed]),
    ] {
        let id = fx.start();
        let state = fx.implement(&id, "private");
        fx.resume(&id, &state);
        fx.read_pair();
        fx.findings(items);
        let result = fx.settled(&id);
        assert_eq!(result["state"], "inconclusive");
        assert_ne!(
            result["verification"]["evidence"]["findings"][0]["disposition"],
            "satisfied"
        );
        assert!(!fx.decision(&result, "accept").status.success());
        assert!(fx.decision(&result, "reject").status.success());
        let rejected = fx.call(&["review", &id]);
        assert_eq!(rejected["state"], "rejected");
        assert_eq!(rejected["decision"]["reason"], "inspected fixture");
        assert!(!fx.decision(&result, "reject").status.success());
        assert!(path(&result["implementation"]["cwd"])
            .join("README.md")
            .is_file());
    }
}

#[test]
fn concurrent_and_interrupted_decisions_cannot_overwrite_a_winner() {
    let fx = Fixture::new("before", "grep -q private README.md", true);
    for other in ["accept", "reject"] {
        let view = fx.ready();
        let (a, b) = std::thread::scope(|scope| {
            let a = scope.spawn(|| fx.decision(&view, "accept"));
            let b = scope.spawn(|| fx.decision(&view, other));
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_ne!(a.status.success(), b.status.success());
        assert!(!fx.decision(&view, "accept").status.success());
        assert!(!fx.decision(&view, "reject").status.success());
    }
    let view = fx.ready();
    let dir = path(&view["implementation"]["artifacts"]);
    fs::write(dir.join("decision-intent.json"), "\"intent\"").unwrap();
    assert!(!fx.decision(&view, "accept").status.success());
    fs::write(dir.join("decision.json"), "{").unwrap();
    assert!(!fx.decision(&view, "reject").status.success());
    let review = fx.call(&["review", view["id"].as_str().unwrap()]);
    assert_eq!(review["state"], "stale");
    assert_eq!(review["human_accepted"], false);
}

#[test]
fn policy_change_and_cancellation_stop_review() {
    let fx = Fixture::new("before", "grep -q private README.md", true);
    let id = fx.start();
    let state = fx.implement(&id, "private");
    let config = fx.home.path().join("config.toml");
    let original = fs::read_to_string(&config).unwrap();
    fs::write(&config, original.replace("accept-edits", "bypass")).unwrap();
    fx.resume(&id, &state);
    let result = fx.settled(&id);
    assert_eq!(result["verification"]["failure_step"], "policy");
    assert!(!fx.decision(&result, "accept").status.success());
    fs::write(config, original).unwrap();
    let id = fx.start();
    let state = fx.implement(&id, "private");
    let cancelled = fx.call(&["cancel", &id]);
    assert!(!fx.decision(&state, "accept").status.success());
    assert!(!fx.decision(&cancelled, "accept").status.success());
    assert_eq!(cancelled["state"], "cancelled");
}

#[test]
fn unexpected_baseline_success_stops_before_candidate_command() {
    let fx = Fixture::new("before", "true", true);
    fs::write(
        fx.home.path().join("plan.toml"),
        r#"criteria=["Explain what is stored"]
checks=[{command="true",target="baseline",expected_exit=1},{command="true",target="candidate"}]"#,
    )
    .unwrap();
    let id = fx.start();
    let state = fx.implement(&id, "private");
    fx.resume(&id, &state);
    let view = fx.verify(&id);
    let evidence = &view["verification"]["evidence"];
    assert_eq!(view["state"], "verification_failed");
    assert_eq!(
        evidence["checks"][0]["classification"],
        "unexpected_success"
    );
    assert_eq!(evidence["checks"][1]["status"], "not_executed");
    assert!(!fx.decision(&view, "accept").status.success());
}

#[test]
fn single_authorized_handoff_and_cancel_during_verification() {
    let fx = Fixture::new("before", "true", true);
    let id = fx.start();
    let state = fx.implement(&id, "private");
    let candidate = state["candidate_id"].as_str().unwrap();
    let launch = || {
        fx.run(&["objective", "resume", &id, "--candidate", candidate])
            .status
            .success()
    };
    std::thread::scope(|s| {
        let a = s.spawn(launch);
        let b = s.spawn(launch);
        assert_ne!(a.join().unwrap(), b.join().unwrap());
    });
    let verifying = fx.call(&["status", &id]);
    assert_eq!(verifying["state"], "verifying");
    assert!(!fx.decision(&verifying, "accept").status.success());
    let stopped = fx.call(&["cancel", &id]);
    assert!(!fx.decision(&stopped, "accept").status.success());
    assert!(!launch());
    let deadline = Instant::now() + Duration::from_secs(10);
    while fx.call(&["status", &id])["state"] != "cancelled" {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn unauthorized_actual_extra_change_invalidates_maker_report() {
    let fx = Fixture::new("before", "true", true);
    let id = fx.start();
    fx.reply(
        "Write",
        json!({"file_path":"README.md","content":"private"}),
    );
    let state = fx.call(&["status", &id]);
    fs::write(
        path(&state["implementation"]["cwd"]).join("other"),
        "surprise",
    )
    .unwrap();
    fx.report("ready");
    let state = fx.settled(&id);
    assert_eq!(state["state"], "implementation_stopped");
    assert_eq!(state["can_authorize_verification"], false);
}
