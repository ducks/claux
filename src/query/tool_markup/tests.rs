use super::*;
use crate::api::{ApiFailureKind, OpenAICompatProvider};
use crate::permissions::PermissionMode;
use crate::query::{Engine, SteeringQueue, StreamEvent};
use crate::test_support::RecordingSseServer;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

const BROKEN: &str = "<｜tool｜><｜name｜>Bash</｜name｜><｜content｜>\
                      <｜arg｜><｜name｜>command</｜name｜><｜content｜>printf fixture";

fn stream(deltas: Vec<Value>, finish: &str) -> String {
    let mut frames = String::new();
    for delta in deltas {
        let event = json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]});
        frames.push_str(&format!("data: {event}\n\n"));
    }
    let terminal = json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}]});
    let usage = json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":5}});
    format!("{frames}data: {terminal}\n\ndata: {usage}\n\ndata: [DONE]\n\n")
}

fn broken() -> String {
    let mut deltas = vec![json!({"reasoning":"rejected reasoning","content":"Checking files."})];
    deltas.extend(BROKEN.chars().map(|c| json!({"content":c.to_string()})));
    stream(deltas, "stop")
}

fn read(id: &str, path: &std::path::Path, content: &str) -> String {
    let args = json!({"file_path":path}).to_string();
    stream(
        vec![
            json!({"reasoning_content":"accepted reasoning","content":content,"tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":"Read","arguments":"{"}}]}),
            json!({"tool_calls":[{"index":0,"function":{"arguments":&args[1..]}}]}),
        ],
        "tool_calls",
    )
}

async fn fixture(bodies: Vec<String>) -> (Engine, RecordingSseServer) {
    let server = RecordingSseServer::start(bodies).await;
    let provider =
        OpenAICompatProvider::new(&server.base_url, "fixture-key", "fixture", "local", None)
            .with_openrouter_compat(true)
            .with_reasoning_content_replay(true);
    let engine = Engine::for_tests(
        Box::new(provider),
        SteeringQueue::default(),
        PermissionMode::Bypass,
    );
    (engine, server)
}

#[test]
fn stream_holds_only_candidate_suffix_across_every_boundary() {
    for (i, _) in BROKEN.char_indices() {
        let mut guard = TextStream::default();
        let mut text = format!("Working 🐧.{}", &BROKEN[..i]);
        assert_eq!(guard.next(&text, false), "Working 🐧.");
        text.push_str(&BROKEN[i..]);
        assert_eq!(guard.next(&text, false), "");
        guard.discard_pending(&mut text);
        assert_eq!(text, "Working 🐧.");
    }
    let mut guard = TextStream::default();
    assert_eq!(guard.next("a <", false), "a ");
    assert_eq!(guard.next("a < b", false), "< b");
}

#[tokio::test]
async fn malformed_tool_markup_recovers_with_a_real_call_and_keeps_prior_pairs() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("fixture");
    std::fs::write(&path, "read result").unwrap();
    let (mut engine, server) = fixture(vec![
        read("before", &path, "First. "),
        broken(),
        read("corrected", &path, ""),
        stream(vec![json!({"content":"Done."})], "stop"),
    ])
    .await;
    let result = engine
        .submit("inspect", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result, "First. Done.");
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(engine.cost.rounds, 4);
    assert_eq!(
        (engine.cost.input_tokens, engine.cost.output_tokens),
        (48, 20)
    );
    assert_eq!(engine.model_trace[1].status, "retry");
    assert_eq!(
        engine.model_trace[1].failure,
        Some(ApiFailureKind::MalformedToolMarkup)
    );
    assert_eq!(
        engine.model_trace[1].usage.as_ref().unwrap().output_tokens,
        5
    );
    assert!(engine.last_failure().is_none());
    assert_eq!(engine.tool_trace().len(), 2);
    for (call, id) in engine.tool_trace().iter().zip(["before", "corrected"]) {
        assert_eq!(call.name, "Read");
        assert_eq!(call.id, id);
        assert!(call.output.contains("read result"));
    }
    assert!(requests[2]["messages"][0]
        .to_string()
        .contains("structured tool interface"));
    assert!(!requests[3]
        .to_string()
        .contains("structured tool interface"));
    let history = requests[3]["messages"].as_array().unwrap();
    for (index, id) in [(2, "before"), (4, "corrected")] {
        assert_eq!(history[index]["tool_calls"][0]["id"], id);
        assert_eq!(history[index]["reasoning_content"], "accepted reasoning");
        assert_eq!(history[index + 1]["tool_call_id"], id);
    }
    for rejected in [
        OPEN,
        "printf fixture",
        "Checking files.",
        "rejected reasoning",
    ] {
        assert!(!serde_json::to_string(&requests).unwrap().contains(rejected));
        assert!(!serde_json::to_string(engine.archive())
            .unwrap()
            .contains(rejected));
    }
}

#[tokio::test]
async fn malformed_tool_markup_exhaustion_is_a_failure_and_never_streams_markup() {
    for budget in [1, 200] {
        let (mut engine, server) = fixture(vec![broken(), broken()]).await;
        engine.set_max_rounds(budget);
        let (tx, mut events) = tokio::sync::mpsc::channel(64);
        let err = engine
            .submit_streaming("inspect", tx, CancellationToken::new())
            .await
            .unwrap_err();
        let attempts = budget.min(2);
        assert_eq!(server.requests().len(), attempts as usize);
        assert!(err.to_string().contains("Incomplete tool markup"));
        assert!(!err.to_string().contains("printf"));
        let failure = engine.last_failure().unwrap();
        assert_eq!(failure.kind, ApiFailureKind::MalformedToolMarkup);
        assert_eq!(failure.kind.exit_code(), 15);
        assert_eq!(failure.attempts, attempts);
        assert_eq!(engine.messages().len(), 1);
        assert_eq!(engine.archive().len(), 1);
        assert!(engine.tool_trace().is_empty());
        assert_eq!(engine.model_trace.last().unwrap().status, "error");
        let mut retries = 0;
        let mut text = String::new();
        while let Some(event) = events.recv().await {
            match event {
                StreamEvent::Text(s) => text.push_str(&s),
                StreamEvent::Retry(_) => retries += 1,
                StreamEvent::ToolStart { .. } | StreamEvent::Done => panic!("bad completion"),
                _ => {}
            }
        }
        assert_eq!(text, "Checking files.".repeat(attempts as usize));
        assert_eq!(retries, attempts - 1);
    }
}

#[tokio::test]
async fn empty_correction_after_a_tool_round_cannot_complete_the_turn() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let (mut engine, _) = fixture(vec![
        read("first", file.path(), "First."),
        broken(),
        stream(vec![], "stop"),
    ])
    .await;
    engine
        .submit("inspect", CancellationToken::new())
        .await
        .unwrap_err();
    let failure = engine.last_failure().unwrap();
    assert_eq!(failure.kind, ApiFailureKind::ProtocolError);
    assert_eq!(failure.attempts, 2);
    assert_eq!(engine.tool_trace().len(), 1);
}

#[tokio::test]
async fn cancellation_discards_buffered_tool_markup_without_retry() {
    // Backpressure on the later events keeps Done behind the cancellation.
    let body = stream(
        vec![
            json!({"content": format!("Starting.{BROKEN}")}),
            json!({"reasoning":"one"}),
            json!({"reasoning":"two"}),
        ],
        "stop",
    );
    let (mut engine, server) = fixture(vec![body]).await;
    let cancel = CancellationToken::new();
    let (tx, mut events) = tokio::sync::mpsc::channel(1);
    let (result, interrupted) = tokio::join!(
        engine.submit_streaming("inspect", tx, cancel.clone()),
        async {
            let mut interrupted = false;
            while let Some(event) = events.recv().await {
                match event {
                    StreamEvent::Text(t) => {
                        assert_eq!(t, "Starting.");
                        cancel.cancel();
                    }
                    StreamEvent::Interrupted => interrupted = true,
                    StreamEvent::Retry(_) | StreamEvent::Done => panic!("unexpected completion"),
                    _ => {}
                }
            }
            interrupted
        }
    );
    result.unwrap();
    assert!(interrupted);
    assert_eq!(server.requests().len(), 1);
    assert!(engine.tool_trace().is_empty());
    assert!(!serde_json::to_string(engine.archive())
        .unwrap()
        .contains(OPEN));
}

#[tokio::test]
async fn malformed_tool_markup_examples_remain_prose() {
    for answer in [
        format!("```xml\n{BROKEN}\n```"),
        format!("Quote: `{BROKEN}`"),
        format!("> {BROKEN}"),
        format!("The syntax is misleading:\n{BROKEN}"),
        format!("“{BROKEN}”"),
        format!("{BROKEN}{CLOSE}"),
        format!("This delimiter is {OPEN}."),
    ] {
        let (mut engine, server) =
            fixture(vec![stream(vec![json!({"content":answer})], "stop")]).await;
        assert_eq!(
            engine
                .submit("describe", CancellationToken::new())
                .await
                .unwrap(),
            answer
        );
        assert_eq!(server.requests().len(), 1);
    }
}

#[tokio::test]
async fn real_structured_call_wins_even_when_text_looks_like_markup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, "safe").unwrap();
    let (mut engine, _) = fixture(vec![
        read("real", &path, BROKEN),
        stream(vec![json!({"content":"ok"})], "stop"),
    ])
    .await;
    assert_eq!(
        engine
            .submit("inspect", CancellationToken::new())
            .await
            .unwrap(),
        format!("{BROKEN}ok")
    );
    assert_eq!(engine.tool_trace().len(), 1);
    assert_eq!(engine.tool_trace()[0].id, "real");
}
