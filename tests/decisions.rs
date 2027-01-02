use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn invoke(status: u16, payload: Value) -> std::process::Output {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v1/systemone", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let worker = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut stream = loop {
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(e) => panic!("decision request missing: {e}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&stream);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut headers).unwrap() > 0);
        }
        let headers = headers.to_lowercase();
        assert!(headers.starts_with("post /v1/systemone "));
        assert!(headers.contains("authorization: bearer fixture-key"));
        let len: usize = headers
            .lines()
            .find_map(|s| s.strip_prefix("content-length: "))
            .unwrap()
            .parse()
            .unwrap();
        let mut bytes = vec![0; len];
        reader.read_exact(&mut bytes).unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["model"], "fixture/model");
        assert_eq!(body["state"]["ticket"], "example");
        assert_eq!(body["questions"]["urgent"]["type"], "noul");
        assert!(body.get("messages").is_none());
        let data = payload.to_string();
        write!(
            stream,
            "HTTP/1.1 {status} Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
            data.len()
        )
        .unwrap();
    });
    let home = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_claux"))
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("XDG_DATA_HOME", home.path())
        .env("CLAUX_DECISION_TEST", "fixture-key")
        .env("OPENROUTER_API_KEY", "unused")
        .args([
            "decide",
            "--model",
            "fixture/model",
            "--endpoint",
            &endpoint,
            "--api-key-env",
            "CLAUX_DECISION_TEST",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let request = json!({"state":{"ticket":"example"},"questions":{"urgent":{"type":"noul","instructions":"Urgent?"}}});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(request.to_string().as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    worker.join().unwrap();
    output
}

#[test]
fn decisions_round_trip_with_provider_usage() {
    let payload = json!({"answers":{"urgent":{"type":"noul","noul":0.3}},"usage":{"input_tokens":25,"cost":0.00001},"id":"fixture"});
    let out = invoke(200, payload.clone());
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        payload
    );
}

#[test]
fn decisions_preserve_failure_classes_and_omit_error_bodies() {
    for (status, code) in [(401, 12), (429, 11), (200, 15)] {
        let out = invoke(
            status,
            json!({"error":{"message":"fixture-key private-marker"}}),
        );
        assert_eq!(out.status.code(), Some(code));
        assert!(out.stdout.is_empty());
        let message = String::from_utf8_lossy(&out.stderr);
        assert!(!message.contains("fixture-key") && !message.contains("private-marker"));
    }
}

#[test]
fn refuses_echoed_credentials_in_provider_metadata() {
    let out = invoke(
        200,
        json!({"answers":{"urgent":{"type":"noul","noul":0.4}}, "warnings":["Bearer fixture-key"]}),
    );
    assert_eq!(out.status.code(), Some(15));
    assert!(out.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("fixture-key"));
}

#[test]
fn custom_destinations_never_inherit_default_auth() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_claux"))
        .env("OPENROUTER_API_KEY", "unused")
        .args([
            "systemone",
            "--endpoint",
            "http://127.0.0.1:1/v1/systemone",
            "--model",
            "fixture",
        ])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child.stdin.take().unwrap().write_all(br#"{"state":"sample","questions":{"urgent":{"type":"noul","instructions":"Urgent?"}}}"#).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--api-key-env"));
}

#[test]
fn cli_starts_on_windows_or_with_small_linux_stack() {
    // A stack overflow can terminate the process before clap even sees the
    // arguments. Run a separate process so the test can report its exit code.
    let binary = env!("CARGO_BIN_EXE_claux");
    #[cfg(target_os = "linux")]
    let mut command = {
        let mut command = Command::new("bash");
        command.args([
            "-c",
            r#"ulimit -c 0 && ulimit -s 1024 && exec "$0" "$@""#,
            binary,
        ]);
        command
    };
    #[cfg(not(target_os = "linux"))]
    let mut command = Command::new(binary);
    let output = command.arg("--version").output().unwrap();
    assert!(output.status.success(), "CLI startup failed: {output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains(env!("CARGO_PKG_VERSION")));
}
