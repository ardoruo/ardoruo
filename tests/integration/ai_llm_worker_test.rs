//! `AI-05b` LLM Worker 整合測試（真實 TCP mock HTTP 伺服器）。
//!
//! 驗證四條驗收路徑：
//! - OpenAI-Compatible 正常回應 → `LlmResponseStatus::Ready`。
//! - 端點逾時 → 立即降級且 Worker 繼續服務後續請求（不卡住）。
//! - 回應格式錯誤／HTTP 錯誤 → 安全丟棄並回傳降級訊號，不 panic。
//! - 請求通道滿 → `try_dispatch` 立即回傳背壓降級訊號，呼叫端零阻塞。

use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bevy_ecs::prelude::Entity;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use ardor_uo::core::ecs::systems::ai_circuit_breaker::AiFallbackReason;
use ardor_uo::core::ecs::systems::ai_llm_client::{
    LlmClientConfig, OpenAiCompatibleClient, SharedLlmClient,
};
use ardor_uo::core::ecs::systems::ai_llm_worker::{
    DialogRequest, LlmDispatchOutcome, LlmRequest, LlmRequestPayload, LlmResponse,
    LlmResponsePayload, LlmWorkerChannel, LlmWorkerConfig,
};

type TestResult = Result<(), Box<dyn Error + Send + Sync>>;

/// Mock HTTP 回應腳本（依 accept 順序依序回覆）。
struct MockReply {
    status: &'static str,
    body: String,
    delay: Duration,
}

impl MockReply {
    fn ok(content: &str) -> Self {
        let body = serde_json::json!({
            "choices": [ { "message": { "role": "assistant", "content": content } } ]
        })
        .to_string();
        Self {
            status: "200 OK",
            body,
            delay: Duration::ZERO,
        }
    }

    fn delayed_ok(content: &str, delay: Duration) -> Self {
        Self {
            delay,
            ..Self::ok(content)
        }
    }

    fn status(status: &'static str) -> Self {
        Self {
            status,
            body: String::new(),
            delay: Duration::ZERO,
        }
    }
}

/// 啟動只服務 `replies` 筆請求的 mock HTTP 伺服器，回傳 `base_url` 與任務把手。
async fn spawn_mock_server(
    replies: Vec<MockReply>,
) -> Result<(String, JoinHandle<()>), Box<dyn Error + Send + Sync>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        for reply in replies {
            let Ok((mut socket, _peer)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buffer = [0u8; 16 * 1024];
                let _ = socket.read(&mut buffer).await;
                if !reply.delay.is_zero() {
                    tokio::time::sleep(reply.delay).await;
                }
                let raw = format!(
                    "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    reply.status,
                    reply.body.len(),
                    reply.body
                );
                let _ = socket.write_all(raw.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    Ok((format!("http://{address}/v1"), handle))
}

fn openai_client(base_url: String) -> Result<SharedLlmClient, Box<dyn Error + Send + Sync>> {
    let config = LlmClientConfig::new(base_url, "mock-model")?;
    Ok(Arc::new(OpenAiCompatibleClient::new(config)?))
}

fn dialog_request(channel: &LlmWorkerChannel, entity: Entity, text: &str) -> LlmRequest {
    LlmRequest::new(
        channel.next_request_id(),
        entity,
        LlmRequestPayload::GenerateDialog(DialogRequest::new("guard", "traveler", text)),
    )
}

async fn receive(channel: &LlmWorkerChannel) -> LlmResponse {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(response) = channel.try_recv_response() {
            return response;
        }
        assert!(Instant::now() < deadline, "等待 LLM 回應逾時");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn worker_returns_dialog_from_openai_compatible_endpoint() -> TestResult {
    let (base_url, server) =
        spawn_mock_server(vec![MockReply::ok(r#"{"dialog":"Stay safe, traveler."}"#)]).await?;
    let (channel, receiver) = LlmWorkerChannel::bounded(4, 4);
    let _worker = receiver
        .into_worker(openai_client(base_url)?, LlmWorkerConfig::new(2_000))
        .spawn();

    let entity = Entity::from_bits(11);
    let request_id = channel.next_request_id();
    let request = LlmRequest::new(
        request_id,
        entity,
        LlmRequestPayload::GenerateDialog(DialogRequest::new(
            "guard",
            "traveler",
            "greet the traveler",
        )),
    );
    assert_eq!(channel.try_dispatch(request), LlmDispatchOutcome::Accepted);

    let response = receive(&channel).await;
    assert_eq!(response.request_id, request_id);
    assert_eq!(response.entity, entity);
    assert_eq!(
        response.payload(),
        Some(&LlmResponsePayload::Dialog {
            text: "Stay safe, traveler.".to_string()
        })
    );
    assert_eq!(channel.stats().responses_sent, 1);

    server.await?;
    Ok(())
}

#[tokio::test]
async fn timeout_degrades_and_worker_keeps_serving() -> TestResult {
    let (base_url, server) = spawn_mock_server(vec![
        MockReply::delayed_ok(r#"{"dialog":"late"}"#, Duration::from_millis(400)),
        MockReply::ok(r#"{"dialog":"on time"}"#),
    ])
    .await?;
    let (channel, receiver) = LlmWorkerChannel::bounded(4, 4);
    let _worker = receiver
        .into_worker(openai_client(base_url)?, LlmWorkerConfig::new(80))
        .spawn();

    let entity = Entity::from_bits(12);
    assert_eq!(
        channel.try_dispatch(dialog_request(&channel, entity, "slow request")),
        LlmDispatchOutcome::Accepted
    );
    assert_eq!(
        channel.try_dispatch(dialog_request(&channel, entity, "fast request")),
        LlmDispatchOutcome::Accepted
    );

    let first = receive(&channel).await;
    assert_eq!(first.fallback_reason(), Some(AiFallbackReason::Timeout));
    assert!(first.payload().is_none());

    let second = receive(&channel).await;
    assert!(second.payload().is_some(), "Worker 逾時後仍須服務下一筆");
    assert_eq!(channel.stats().timeouts_total, 1);

    server.await?;
    Ok(())
}

#[tokio::test]
async fn malformed_payload_is_discarded_safely() -> TestResult {
    let (base_url, server) =
        spawn_mock_server(vec![MockReply::ok("I cannot answer that in JSON")]).await?;
    let (channel, receiver) = LlmWorkerChannel::bounded(4, 4);
    let _worker = receiver
        .into_worker(openai_client(base_url)?, LlmWorkerConfig::new(2_000))
        .spawn();

    assert_eq!(
        channel.try_dispatch(dialog_request(&channel, Entity::from_bits(13), "malformed")),
        LlmDispatchOutcome::Accepted
    );

    let response = receive(&channel).await;
    assert_eq!(
        response.fallback_reason(),
        Some(AiFallbackReason::PrimaryFailed)
    );
    assert_eq!(channel.stats().parse_failures_total, 1);
    assert_eq!(channel.stats().responses_sent, 1);

    server.await?;
    Ok(())
}

#[tokio::test]
async fn http_error_status_degrades_without_panic() -> TestResult {
    let (base_url, server) =
        spawn_mock_server(vec![MockReply::status("503 Service Unavailable")]).await?;
    let (channel, receiver) = LlmWorkerChannel::bounded(4, 4);
    let _worker = receiver
        .into_worker(openai_client(base_url)?, LlmWorkerConfig::new(2_000))
        .spawn();

    assert_eq!(
        channel.try_dispatch(dialog_request(&channel, Entity::from_bits(14), "unhealthy")),
        LlmDispatchOutcome::Accepted
    );

    let response = receive(&channel).await;
    assert_eq!(
        response.fallback_reason(),
        Some(AiFallbackReason::PrimaryFailed)
    );
    assert_eq!(channel.stats().transport_failures_total, 1);

    server.await?;
    Ok(())
}

#[tokio::test]
async fn bounded_channel_reports_backpressure_immediately() -> TestResult {
    let (channel, _receiver) = LlmWorkerChannel::bounded(1, 1);
    let entity = Entity::from_bits(15);

    assert_eq!(
        channel.try_dispatch(dialog_request(&channel, entity, "first")),
        LlmDispatchOutcome::Accepted
    );
    let started = Instant::now();
    let outcome = channel.try_dispatch(dialog_request(&channel, entity, "second"));
    assert_eq!(
        outcome,
        LlmDispatchOutcome::Degraded(AiFallbackReason::ConcurrencyLimited)
    );
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "背壓必須立即回報，不得阻塞"
    );
    assert!(channel.try_recv_response().is_none());
    assert_eq!(channel.stats().requests_rejected_full, 1);
    Ok(())
}
