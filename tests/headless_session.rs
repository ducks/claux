#![cfg(target_os = "linux")]
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::Command,
    sync::mpsc,
};

fn isolated(home: &Path, config: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_claux"));
    command
        .current_dir(home)
        .env("HOME", home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("CLAUX_TEST_KEY", "fixture")
        .env("UNRECOGNIZED_SETTING", "new-private-value")
        .arg("--config")
        .arg(config);
    command
}

fn run(home: &Path, config: &Path, args: &[&str]) -> Value {
    let output = isolated(home, config).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
#[test]
fn one_shot_session_persists_and_resumes_with_prior_history() {
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    let (started, waiting) = mpsc::channel();
    let (release, proceed) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        for n in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut len = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            tx.send(serde_json::from_slice::<Value>(&body).unwrap())
                .unwrap();
            if n == 1 {
                started.send(()).unwrap();
                proceed
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .unwrap();
            }
            let chunk = json!({"choices":[{"index":0,"delta":{"content":format!("answer-{n}")},"finish_reason":"stop"}]});
            let payload = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",payload.len(),payload).unwrap();
        }
    });
    let config = home.path().join("config.toml");
    fs::write(&config,format!("default_model = \"test\"\n[providers.fixture]\ntype = \"openai\"\nbase_url = \"http://127.0.0.1:{port}/v1\"\napi_key_env = \"CLAUX_TEST_KEY\"\n[model_profiles.test]\nprovider = \"fixture\"\nmodel = \"fixture-model\"\ncontext_window = 32000\n")).unwrap();
    let events = home.path().join("events.jsonl");
    let first = run(
        home.path(),
        &config,
        &[
            "--print",
            "first prompt new-private-value",
            "--persist-session",
            "--output-format",
            "json",
            "--event-log",
            events.to_str().unwrap(),
        ],
    );
    let id = first["session_id"].as_str().unwrap();
    assert_eq!(first["result"], "answer-0");
    let event_text = fs::read_to_string(&events).unwrap();
    let records: Vec<Value> = event_text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.first().unwrap()["event"], "turn_started");
    assert_eq!(records.last().unwrap()["event"], "turn_finished");
    assert!(records
        .iter()
        .any(|event| event["event"] == "model_request"));
    assert!(!event_text.contains("first prompt"));
    assert!(!event_text.contains("answer-0"));
    let other = home.path().join("other");
    fs::create_dir(&other).unwrap();
    for extra in [vec![], vec!["-p", "wrong project"]] {
        let output = isolated(home.path(), &config)
            .current_dir(&other)
            .args(["--resume", id])
            .args(extra)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("original working directory"));
    }
    let changed = format!("http://127.0.0.1:{port}/v2");
    let rejected = isolated(home.path(), &config)
        .args(["--resume", id, "--base-url", &changed, "-p", "blocked"])
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("--accept-endpoint-change"));

    let active = isolated(home.path(), &config)
        .args([
            "--resume",
            id,
            "-p",
            "preserved turn",
            "--output-format",
            "json",
            "--transcript",
        ])
        .arg(&other)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    waiting
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    let concurrent = isolated(home.path(), &config)
        .args(["--resume", id, "-p", "concurrent"])
        .output()
        .unwrap();
    release.send(()).unwrap();
    assert!(!concurrent.status.success());
    assert!(String::from_utf8_lossy(&concurrent.stderr).contains("Cannot lock session"));
    let failed = active.wait_with_output().unwrap();
    assert!(!failed.status.success());
    let result: Value = serde_json::from_slice(&failed.stdout).unwrap();
    assert_eq!(result["result"], "answer-1");
    assert!(result["artifact_errors"][0]
        .as_str()
        .unwrap()
        .contains("Transcript"));
    let second = run(
        home.path(),
        &config,
        &[
            "--print",
            "second prompt",
            "--base-url",
            &changed,
            "--accept-endpoint-change",
            "--resume",
            id,
            "--output-format",
            "json",
        ],
    );
    assert_eq!(second["session_id"], id);
    assert_eq!(second["result"], "answer-2");
    let _initial = rx.recv().unwrap();
    let _first = rx.recv().unwrap();
    let request = rx.recv().unwrap();
    let messages = request["messages"].to_string();
    assert!(messages.contains("first prompt"));
    assert!(messages.contains("first prompt [redacted]"));
    assert!(!messages.contains("new-private-value"));
    assert!(messages.contains("answer-0"));
    assert!(messages.contains("preserved turn"));
    assert!(messages.contains("answer-1"));
    assert!(messages.contains("second prompt"));
    worker.join().unwrap();
}

#[test]
fn secrets_are_filtered_before_the_next_model_request_and_transcript() {
    const SECRET: &str = "fixture-secret-value";
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let dir = home.join("config/claux");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("secrets.toml"),
        "[requests.profile]\nenv='EXAMPLE_CREDENTIAL'\nurl='https://example.org/profile'\n",
    )
    .unwrap();
    fs::write(
        home.join("fixture.txt"),
        format!("value={SECRET}\nopaque=never-listed-token"),
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    fs::write(dir.join("config.toml"),format!("default_model = \"test\"\n[providers.fixture]\ntype = \"openai\"\nbase_url = \"http://127.0.0.1:{port}/v1\"\napi_key_env = \"CLAUX_TEST_KEY\"\n[model_profiles.test]\nprovider = \"fixture\"\nmodel = \"fixture-model\"\ncontext_window = 32000\n")).unwrap();
    let path = home.join("fixture.txt");
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(dir.join("config.toml"))
            .unwrap(),
        "\n[environment]\nallow=['PATH','HOME','PWD','PUBLIC_BUILD','EXAMPLE_CREDENTIAL']"
    )
    .unwrap();
    fs::write(
        home.join(".claux.toml"),
        "[environment]\nrequest=['NEVER_LISTED']",
    )
    .unwrap();
    let worker = std::thread::spawn(move || {
        let mut bodies = vec![];
        for round in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
            }
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).unwrap();
            bodies.push(String::from_utf8(bytes).unwrap());
            let call = |index, name: &str, args: Value| json!({"index":index,"id":format!("id{index}"),"type":"function","function":{"name":name,"arguments":args.to_string()}});
            let chunks = if round == 0 {
                vec![
                    json!({"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[
                    call(0,"Read",json!({"file_path":path})),
                    call(1,"SecretFetch",json!({"request":"profile"})),
                    call(2,"Bash",json!({"command":"if test -z \"$EXAMPLE_CREDENTIAL$NEVER_LISTED\"; then echo stripped; else echo inherited; fi; echo \"$PUBLIC_BUILD\""})),
                    call(3,"Write",json!({"file_path":path,"content":SECRET}))
                ]},"finish_reason":"tool_calls"}]}),
                ]
            } else {
                vec![
                    json!({"choices":[{"index":0,"delta":{"content":"fixture-sec"}}]}),
                    json!({"choices":[{"index":0,"delta":{"content":"ret-value"},"finish_reason":"stop"}]}),
                ]
            };
            let payload = chunks
                .into_iter()
                .map(|v| format!("data: {v}\n\n"))
                .collect::<String>()
                + "data: [DONE]\n\n";
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",payload.len(),payload).unwrap();
        }
        bodies
    });
    // Values outside the allow list above are protected, and the scratch
    // path sits under the caller's TMPDIR (and similar path variables), so
    // an inherited environment would block the fixture Read and Write.
    let output = Command::new(env!("CARGO_BIN_EXE_claux"))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .current_dir(home)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("CLAUX_TEST_KEY", "fixture")
        .env("EXAMPLE_CREDENTIAL", SECRET)
        .env("NEVER_LISTED", "never-listed-token")
        .env("PUBLIC_BUILD", "public-build-number")
        .args([
            "--trust-project",
            "--permission-mode",
            "bypass",
            "--print",
            SECRET,
            "--transcript",
            "transcript.json",
            "--output-format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bodies = worker.join().unwrap();
    assert!(bodies[0].contains("SecretFetch"));
    assert!(!bodies.join("").contains(SECRET));
    assert!(bodies[1].contains("value=[redacted]"));
    assert!(bodies[1].contains("opaque=[redacted]"));
    assert!(!bodies.join("").contains("never-listed-token"));
    assert!(bodies[1].contains("Permission denied"));
    assert!(bodies[1].contains("protected credential"));
    let request: Value = serde_json::from_str(&bodies[1]).unwrap();
    let results = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].to_string())
        .collect::<String>();
    assert!(results.contains("stripped"), "{results}");
    assert!(!results.contains("inherited"));
    assert!(results.contains("public-build-number"));
    assert_eq!(
        fs::read_to_string(home.join("fixture.txt")).unwrap(),
        format!("value={SECRET}\nopaque=never-listed-token")
    );
    let transcript = fs::read_to_string(home.join("transcript.json")).unwrap();
    assert!(!transcript.contains(SECRET));
    assert!(!transcript.contains("never-listed-token"));
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["result"],
        "[redacted]"
    );
}
