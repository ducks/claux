//! Offline provider-boundary checks. No credentials or remote calls.
use crate::api::ToolDefinition;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn configured_timeouts_reach_every_provider_and_keep_cancellation() {
    for (kind, protocol) in [
        ("anthropic", "chat_completions"),
        ("openai", "chat_completions"),
        ("openai", "responses"),
    ] {
        for send_headers in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut bytes = [0; 8192];
                assert!(socket.read(&mut bytes).await.unwrap() > 0);
                if send_headers {
                    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap();
                    socket.flush().await.unwrap();
                }
                tokio::time::sleep(Duration::from_secs(10)).await;
            });
            let config: crate::config::Config = toml::from_str(&format!(
                r#"
                [providers.fixture]
                type = "{kind}"
                protocol = "{protocol}"
                base_url = "http://{address}"
                api_key = "test-only"
                [providers.fixture.timeouts]
                headers_seconds = 1
                stream_idle_seconds = 1
                [model_profiles.fixture]
                provider = "fixture"
                model = "fixture"
                context_window = 4194304
            "#
            ))
            .unwrap();
            let resolved = config.resolve_model("fixture").unwrap();
            let provider = crate::build_provider(&resolved).unwrap();
            let result = tokio::time::timeout(Duration::from_secs(5), async {
                let response = provider
                    .stream(
                        &[],
                        "system",
                        &[] as &[ToolDefinition],
                        1024,
                        CancellationToken::new(),
                    )
                    .await;
                if send_headers {
                    let mut stream = response.unwrap();
                    let Some(crate::api::ApiEvent::Error(error)) = stream.recv().await else {
                        panic!("silent stream must report failure");
                    };
                    assert!(error.message.contains("no data for 1 seconds"));
                } else {
                    let error = match response {
                        Ok(_) => panic!("expected header timeout"),
                        Err(e) => e,
                    };
                    assert!(error.to_string().contains("waiting for response headers"));
                }
            })
            .await;
            server.abort();
            result.expect("configured one-second timeout was not applied");

            let cancel = CancellationToken::new();
            cancel.cancel();
            let result = tokio::time::timeout(
                Duration::from_secs(1),
                provider.stream(&[], "system", &[], 1024, cancel),
            )
            .await
            .unwrap();
            assert!(result.is_err());
        }
    }
}
