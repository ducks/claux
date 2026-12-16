//! Exercise detached workers against a local provider, with isolated storage.
#![cfg(target_os = "linux")]
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::mpsc;
use std::time::Duration;

fn cli(home: &Path, args: &[&str]) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_claux"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("HOME", home)
        .env("CLAUX_TEST_KEY", "local-fixture-key")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn json_output(output: Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn detached_followups_worktrees_and_event_replay() {
    run_scenario(false, None);
}

#[test]
fn structured_handoff_holds_queued_inputs_until_explicit_resume() {
    run_scenario(true, None);
}

#[test]
fn chat_stops_if_the_repair_does_not_change_the_worktree() {
    run_scenario(false, Some("unchanged"));
}

#[test]
fn trusted_chat_discovers_checks_repairs_an_edit_and_skips_questions() {
    run_scenario(false, Some("automatic"));
}

#[test]
fn chat_verification_repairs_once_then_disarms() {
    run_scenario(false, Some("chat"));
}

#[test]
fn verification_repairs_and_invalidates_after_edit() {
    run_scenario(true, Some("bypass"));
}

#[test]
fn verification_cannot_override_plan_permissions() {
    run_scenario(true, Some("plan"));
}

#[test]
fn model_can_start_a_restricted_background_worker() {
    run_model_worker(false);
}

#[test]
fn model_can_delegate_to_a_different_provider_profile() {
    run_model_worker(true);
}

fn run_model_worker(select_reviewer: bool) {
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (requests_tx, requests_rx) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut count = 0;
        let mut worker_reports = 0;
        while count < 4 && std::time::Instant::now() < deadline {
            let (mut stream, _) = match listener.accept() {
                Ok(value) => value,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                headers.push_str(&line);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let mut request: Value = serde_json::from_slice(&body).unwrap();
            request["fixture_headers"] = json!(headers);
            let worker = request.to_string().contains("Managed task report contract");
            let followup = request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| message["role"] == "tool");
            let chunk = if worker {
                worker_reports += 1;
                let mut report = json!({"state":"ready_for_review","summary":"Research complete"});
                if worker_reports == 1 {
                    report["acceptance_checks_passed"] = json!(true);
                }
                json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":format!("report-worker-{worker_reports}"),"type":"function","function":{"name":"TaskReport","arguments":report.to_string()}}]},"finish_reason":"tool_calls"}]})
            } else if followup {
                json!({"choices":[{"index":0,"delta":{"content":"Worker started."},"finish_reason":"stop"}]})
            } else {
                json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call-task","type":"function","function":{"name":"TaskManage","arguments":if select_reviewer {json!({"action":"start","prompt":"Inspect the project","model":"glm"}).to_string()} else {json!({"action":"start","prompt":"Inspect the project"}).to_string()}}}]},"finish_reason":"tool_calls"}]})
            };
            requests_tx.send((worker, request)).unwrap();
            let payload = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", payload.len(), payload).unwrap();
            count += 1;
        }
    });
    let config = home.path().join("test.toml");
    fs::write(
        &config,
        format!(
            r#"default_model = "test"
default_profile = "test"
[providers.fixture]
type = "openai"
base_url = "http://127.0.0.1:{port}/v1"
api_key_env = "CLAUX_TEST_KEY"
[providers.reviewer]
type = "openai"
base_url = "http://127.0.0.1:{port}/review/v1"
api_key_env = "CLAUX_REVIEW_KEY"
[model_profiles.glm]
provider = "reviewer"
model = "review-model"
context_window = 32000
[model_profiles.test]
provider = "fixture"
model = "fixture-model"
context_window = 32000
"#
        ),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_claux"))
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("XDG_DATA_HOME", home.path().join("data"))
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env("CLAUX_TEST_KEY", "local-fixture-key")
        .env("CLAUX_REVIEW_KEY", "review-fixture-key")
        .args([
            "--config",
            config.to_str().unwrap(),
            "--permission-mode",
            "bypass",
            "--print",
            "Delegate research",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests: Vec<_> = (0..4)
        .map(|_| requests_rx.recv_timeout(Duration::from_secs(15)).unwrap())
        .collect();
    let worker = &requests.iter().find(|(worker, _)| *worker).unwrap().1;
    for (is_worker, request) in &requests {
        let selected = *is_worker && select_reviewer;
        assert_eq!(
            request["model"],
            if selected {
                "review-model"
            } else {
                "fixture-model"
            }
        );
        let headers = request["fixture_headers"].as_str().unwrap().to_lowercase();
        assert!(headers.starts_with(if selected {
            "post /review/v1/chat/completions "
        } else {
            "post /v1/chat/completions "
        }));
        assert!(headers.contains(if selected {
            "bearer review-fixture-key"
        } else {
            "bearer local-fixture-key"
        }));
    }
    let tasks = home.path().join("data/claux/tasks");
    let task = fs::read_dir(tasks)
        .unwrap()
        .map(|e| e.unwrap().path().join("task.json"))
        .find(|p| p.exists())
        .unwrap();
    let text = fs::read_to_string(task).unwrap();
    assert!(!text.contains("local-fixture-key") && !text.contains("review-fixture-key"));
    let task: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        task["binding"]["profile"],
        if select_reviewer { "glm" } else { "test" }
    );
    assert_eq!(task["options"].as_array().unwrap().last().unwrap(), "plan");
    let names: Vec<_> = worker["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect();
    assert!(names.contains(&"Read"));
    assert!(names.contains(&"TaskReport"));
    assert_eq!(requests.iter().filter(|(worker, _)| *worker).count(), 2);
    assert!(requests
        .iter()
        .filter(|(worker, _)| *worker)
        .last()
        .unwrap()
        .1["messages"]
        .to_string()
        .contains("acceptance_checks_passed"));
    let parent = &requests.iter().find(|(worker, _)| !*worker).unwrap().1;
    assert!(!parent["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["function"]["name"] == "TaskReport"));
    assert!(!names.contains(&"Write"));
    assert!(!names.contains(&"Bash"));
    assert!(!names.contains(&"TaskManage"));
    assert!(requests.iter().any(|(worker, request)| !worker
        && request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "tool"
                && message.to_string().contains("queued_inputs"))));
    server.join().unwrap();
}

fn run_scenario(structured_report: bool, verification: Option<&'static str>) {
    let home = tempfile::tempdir().unwrap();
    let repo = home.path().join("repo");
    fs::create_dir(&repo).unwrap();
    for args in [
        vec!["init"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ],
    ] {
        assert!(Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap()
            .status
            .success());
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (requests_tx, requests_rx) = mpsc::channel();
    let (stop_tx, stop_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let mut count = 0;
        loop {
            if stop_rx.try_recv().is_ok() {
                break;
            }
            let (mut stream, _) = match listener.accept() {
                Ok(s) => s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let request: Value = serde_json::from_slice(&body).unwrap();
            requests_tx.send(request).unwrap();
            count += 1;
            if count == 1 {
                release_rx.recv_timeout(Duration::from_secs(15)).unwrap();
            }
            if count == 3 && verification.is_none() {
                // Leave this stream open long enough to exercise cancellation.
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
            let text = if count == 1 {
                "first answer"
            } else {
                "follow-up answer"
            };
            let chat = verification == Some("chat");
            let delta = if matches!(verification, Some("automatic" | "unchanged")) && count == 1 {
                json!({"role":"assistant","tool_calls":[
                    {"index":0,"id":"proposal","type":"function","function":{"name":"ProposeCriteria","arguments":json!({"criteria":["fixed.txt contains fixed"]}).to_string()}},
                    {"index":1,"id":"initial","type":"function","function":{"name":"Write","arguments":json!({"file_path":"fixed.txt","content":"broken"}).to_string()}}
                ]})
            } else if verification.is_some()
                && verification != Some("unchanged")
                && count == if chat { 2 } else { 3 }
            {
                json!({"role":"assistant","tool_calls":[{"index":0,"id":"fix","type":"function","function":{"name":"Write","arguments":json!({"file_path":"fixed.txt","content":"fixed"}).to_string()}}]})
            } else if structured_report {
                json!({"role":"assistant","content":"Narration is not the handoff. ","tool_calls":[{"index":0,"id":format!("report-{count}"),"type":"function","function":{"name":"TaskReport","arguments":json!({"state":if count == 1 {"waiting"} else {"ready_for_review"},"summary":text}).to_string()}}]})
            } else {
                json!({"role":"assistant","content":text})
            };
            let payload = format!(
                "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                json!({"id":"fixture","choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
                json!({"id":"fixture","choices":[{"index":0,"delta":{},"finish_reason":if structured_report {"tool_calls"} else {"stop"}}],"usage":{"prompt_tokens":10,"completion_tokens":2}})
            );
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", payload.len(), payload).unwrap();
        }
    });
    let config = home.path().join("test.toml");
    fs::write(
        &config,
        format!(
            r#"
default_model = "test"
[providers.fixture]
type = "openai"
base_url = "http://127.0.0.1:{port}/v1"
api_key_env = "CLAUX_TEST_KEY"
[model_profiles.test]
provider = "fixture"
model = "fixture-model"
context_window = 32000
"#
        ),
    )
    .unwrap();
    let plan = home.path().join("plan.toml");
    if matches!(verification, Some("chat" | "automatic" | "unchanged")) {
        let automatic = verification != Some("chat");
        let unchanged = verification == Some("unchanged");
        if automatic {
            fs::write(repo.join("Makefile"), "test:\n\tgrep -q fixed fixed.txt\n").unwrap();
        }
        use std::process::Stdio;
        fs::write(
            &plan,
            "criteria=['file contains fixed']\nchecks=['grep -q fixed fixed.txt']\nrepairs=1",
        )
        .unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_claux"))
            .current_dir(&repo)
            .env("HOME", home.path())
            .env("XDG_DATA_HOME", home.path().join("data"))
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("CLAUX_TEST_KEY", "fixture")
            .env("CLAUX_NO_UPDATE_CHECK", "1")
            .arg("--config")
            .arg(&config)
            .args(if automatic {
                vec!["--trust-project"]
            } else {
                vec![]
            })
            .args(["--permission-mode", "bypass"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Wait for the idle prompt before sending /verify so it cannot be
        // consumed as mid-turn steering while the session is still saving.
        let mut stdout = child.stdout.take().unwrap();
        let (idle, ready) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let mut buf = [0; 1024];
            let mut prompts = 0;
            while let Ok(n) = stdout.read(&mut buf) {
                if n == 0 {
                    break;
                }
                bytes.extend_from_slice(&buf[..n]);
                let count = String::from_utf8_lossy(&bytes)
                    .matches("\x1b[1;34m>\x1b[0m ")
                    .count();
                if count > prompts {
                    prompts = count;
                    idle.send(count).unwrap();
                }
            }
            bytes
        });
        let mut stdin = child.stdin.take().unwrap();
        if automatic {
            writeln!(stdin, "fix file").unwrap()
        } else {
            writeln!(stdin, "/verify {}\nfix file", plan.display()).unwrap();
        }
        release_tx.send(()).unwrap();
        let recv = || requests_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        if automatic {
            assert!(recv()["tools"].to_string().contains("ProposeCriteria"));
            recv();
        } else {
            assert!(recv().to_string().contains("file contains fixed"));
        }
        assert!(recv().to_string().contains("coordinator ran"));
        if !unchanged {
            recv();
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let evidence = home.path().join("data/claux/verification");
        let latest = fs::read_dir(evidence)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
            .join("latest.json");
        loop {
            let record: Value = serde_json::from_slice(&fs::read(&latest).unwrap()).unwrap();
            if unchanged && record["status"] == "failed" {
                assert_eq!(record["attempts"].as_array().unwrap().len(), 1);
                assert!(record["reason"]
                    .as_str()
                    .unwrap()
                    .contains("no workspace change"));
                break;
            }
            if record["status"] == "passed" {
                assert_eq!(record["attempts"].as_array().unwrap().len(), 2);
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{record}");
            std::thread::sleep(Duration::from_millis(30));
        }
        while ready.recv_timeout(Duration::from_secs(10)).unwrap() < if automatic { 2 } else { 3 } {
        }
        writeln!(stdin, "/verify\nexplain file").unwrap();
        recv();
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&reader.join().unwrap()).contains("Last verified request"));
        let record: Value = serde_json::from_slice(&fs::read(&latest).unwrap()).unwrap();
        assert_eq!(record["objective"], "fix file");
        if automatic {
            assert_eq!(
                record["proposed_outcomes"],
                json!(["fixed.txt contains fixed"])
            );
        }
        if unchanged {
            assert_eq!(record["status"], "failed");
            stop_tx.send(()).unwrap();
            server.join().unwrap();
            return;
        }
        if automatic {
            assert_eq!(record["plan"]["checks"], json!(["make test"]));
            assert_eq!(record["attempts"][0]["status"], "failed");
            assert_eq!(record["attempts"][1]["status"], "passed");
        }
        assert_eq!(fs::read_to_string(repo.join("fixed.txt")).unwrap(), "fixed");
        stop_tx.send(()).unwrap();
        server.join().unwrap();
        return;
    }
    let report_args: &[&str] = if let Some(mode) = verification {
        fs::write(
            &plan,
            "criteria=['file contains fixed']\nchecks=['grep -q fixed fixed.txt']\nrepairs=1",
        )
        .unwrap();
        &[
            "--acceptance",
            plan.to_str().unwrap(),
            "--permission-mode",
            mode,
        ]
    } else if structured_report {
        &["--structured-report"]
    } else {
        &[]
    };
    let started = json_output(cli(
        home.path(),
        &[
            "--config",
            config.to_str().unwrap(),
            "task",
            "start",
            "remember this",
            "--cwd",
            repo.to_str().unwrap(),
            "--worktree",
            "--model",
            "test",
            "--timeout",
            "20",
        ]
        .into_iter()
        .chain(report_args.iter().copied())
        .collect::<Vec<_>>()
        .as_slice(),
    ));
    let id = started["id"].as_str().unwrap();
    assert!(started["cwd"].as_str().unwrap().ends_with("worktree"));
    assert!(started["branch"]
        .as_str()
        .unwrap()
        .starts_with("claux-task/"));
    let first_request = requests_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    // Enqueue while the first model request is held open: no second worker and
    // no interruption of the active conversation.
    let queued = json_output(cli(
        home.path(),
        &["task", "send", id, "continue that thought"],
    ));
    assert_eq!(queued["queued_inputs"], 1);
    assert_eq!(queued["worker_active"], true);
    if structured_report {
        let queued = json_output(cli(
            home.path(),
            &["task", "send", id, "third queued request"],
        ));
        assert_eq!(queued["queued_inputs"], 2);
    }
    release_tx.send(()).unwrap();
    let second = json_output(cli(home.path(), &["task", "wait", id, "--timeout", "30"]));
    let second_request = requests_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    if let Some(mode) = verification {
        let v = &second["verification"];
        if mode == "plan" {
            assert_eq!(v["status"], "blocked", "{second}");
            assert!(requests_rx.try_recv().is_err());
        } else {
            assert_eq!(v["status"], "passed", "{second}");
            assert_eq!(v["attempts"][0]["checks"][0]["exit_code"], 2);
            assert_eq!(v["checks"][0]["exit_code"], 0);
            assert!(v["diff"].as_str().unwrap().contains("fixed.txt"));
            assert!(requests_rx
                .try_recv()
                .unwrap()
                .to_string()
                .contains("coordinator ran"));
            let path = Path::new(started["cwd"].as_str().unwrap()).join("fixed.txt");
            assert_eq!(fs::read_to_string(&path).unwrap(), "fixed");
            fs::write(path, "later edit").unwrap();
            let state = json_output(cli(home.path(), &["task", "status", id]));
            assert_eq!(state["verification"]["status"], "stale");
        }
        stop_tx.send(()).unwrap();
        server.join().unwrap();
        return;
    }
    if structured_report {
        assert_eq!(second["task_report"]["state"], "ready_for_review");
        let state = json_output(cli(home.path(), &["task", "status", id]));
        assert_eq!(state["stage"], "ready_for_review");
        assert_eq!(state["queued_inputs"], 1);
        assert!(requests_rx.try_recv().is_err());
        // A stale duplicate worker must not consume a held handoff.
        cli(home.path(), &["task", "worker", id]);
        let state = json_output(cli(home.path(), &["task", "status", id]));
        assert_eq!(state["stage"], "ready_for_review");
        assert_eq!(state["queued_inputs"], 1);
        assert!(requests_rx.try_recv().is_err());
        assert!(first_request
            .to_string()
            .contains("Managed task report contract"));
    } else {
        assert_eq!(second["result"], "follow-up answer");
        assert_eq!(second["task_report"]["state"], "waiting");
    }
    assert!(
        second_request["messages"].as_array().unwrap().len()
            > first_request["messages"].as_array().unwrap().len()
    );
    assert!(second_request.to_string().contains("first answer"));
    let events = cli(home.path(), &["task", "attach", id]);
    assert!(String::from_utf8(events.stdout)
        .unwrap()
        .contains("turn_completed"));
    let state = json_output(cli(home.path(), &["task", "status", id]));
    assert_eq!(state["status"], "idle");
    assert_eq!(state["worker_active"], false);
    let artifact_dir = Path::new(started["artifacts"].as_str().unwrap());
    assert!(!fs::read_to_string(artifact_dir.join("task.json"))
        .unwrap()
        .contains("local-fixture-key"));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        fs::metadata(artifact_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(artifact_dir.join("events.jsonl"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    if structured_report {
        cli(home.path(), &["task", "resume", id]);
    } else {
        cli(home.path(), &["task", "send", id, "wait for cancellation"]);
    }
    requests_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    cli(home.path(), &["task", "cancel", id]);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let state = json_output(cli(home.path(), &["task", "status", id]));
        if state["status"] == "cancelled" && state["worker_active"] == false {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "cancel did not stop the worker"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // A changed transport must fail closed rather than silently change providers.
    let changed = fs::read_to_string(&config)
        .unwrap()
        .replace("/v1", "/different");
    fs::write(&config, changed).unwrap();
    cli(
        home.path(),
        &["task", "send", id, "should not reach a provider"],
    );
    let failed = Command::new(env!("CARGO_BIN_EXE_claux"))
        .env("XDG_DATA_HOME", home.path().join("data"))
        .args(["task", "wait", id, "--timeout", "10"])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(requests_rx.try_recv().is_err());
    // Restore the pinned transport, then retry only the unconsumed launch.
    fs::write(
        &config,
        fs::read_to_string(&config)
            .unwrap()
            .replace("/different", "/v1"),
    )
    .unwrap();
    cli(home.path(), &["task", "retry", id]);
    let retried = json_output(cli(home.path(), &["task", "wait", id, "--timeout", "30"]));
    if structured_report {
        assert_eq!(retried["task_report"]["state"], "ready_for_review");
    } else {
        assert_eq!(retried["result"], "follow-up answer");
    }
    requests_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    // Simulate a worker crash after claiming an input and before the next one.
    let inbox_path = artifact_dir.join("inbox.json");
    let mut inbox: Value = serde_json::from_slice(&fs::read(&inbox_path).unwrap()).unwrap();
    inbox.as_array_mut().unwrap().extend([
        json!({"id":"interrupted-fixture","prompt":"may have run","phase":"claimed"}),
        json!({"id":"queued-fixture","prompt":"continue after recovery","phase":"queued"}),
    ]);
    fs::write(&inbox_path, serde_json::to_vec(&inbox).unwrap()).unwrap();
    fs::write(artifact_dir.join("state.json"), br#"{"status":"running"}"#).unwrap();
    let state = json_output(cli(home.path(), &["task", "status", id]));
    assert_eq!(state["status"], "interrupted");
    let recovered = json_output(cli(
        home.path(),
        &["task", "recover", id, "--abandon", "interrupted-fixture"],
    ));
    assert_eq!(recovered["status"], "cancelled");
    assert_eq!(recovered["queued_inputs"], 1);
    assert!(requests_rx.try_recv().is_err());
    cli(home.path(), &["task", "resume", id]);
    let result = json_output(cli(home.path(), &["task", "wait", id, "--timeout", "30"]));
    assert_eq!(result["input_id"], "queued-fixture");
    let request = requests_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(request.to_string().contains("continue after recovery"));
    assert!(!request.to_string().contains("may have run"));
    let mut inbox: Value = serde_json::from_slice(&fs::read(&inbox_path).unwrap()).unwrap();
    inbox
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"cancelled-fixture","prompt":"do not dispatch","phase":"queued"}));
    fs::write(&inbox_path, serde_json::to_vec(&inbox).unwrap()).unwrap();
    fs::write(artifact_dir.join("state.json"), br#"{"status":"starting"}"#).unwrap();
    fs::write(artifact_dir.join("cancel"), b"").unwrap();
    cli(home.path(), &["task", "worker", id]);
    let state = json_output(cli(home.path(), &["task", "status", id]));
    assert_eq!(state["status"], "cancelled");
    assert_eq!(state["queued_inputs"], 1);
    assert!(requests_rx.try_recv().is_err());
    stop_tx.send(()).unwrap();
    server.join().unwrap();
}
