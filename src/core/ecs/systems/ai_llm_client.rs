//! OpenAI-Compatible LLM 用戶端抽象（`AI-05b`）。
//!
//! 本模組僅負責「把提示詞送出去、把文字收回來」，不接觸 Bevy ECS，
//! 也不決定降級策略（由 [`super::ai_llm_worker`] 統一處理逾時與丟棄）。
//!
//! `[待確認規格]`：
//! - HTTP 用戶端選型（`reqwest` 等）尚未定案；本模組以 [`LlmHttpClient`] 介面
//!   隔離傳輸層，內建 [`OpenAiCompatibleClient`] 只實作 `http://` 的最小
//!   HTTP/1.1 JSON POST（Ollama／vLLM／本機端點預設即為 `http://`）。
//!   `https://` 需要額外 TLS 依賴，一律回傳 [`LlmClientError::UnsupportedScheme`]。
//! - 認證欄位：暫以 `Authorization: Bearer <api_key>` 送出；實際欄位名稱與
//!   多欄位（例如 `api-key`）待確認。
//! - 結構化輸出 JSON Schema 待確認；本模組只負責取出
//!   `choices[0].message.content` 字串，內容解析交由 Worker 嚴格驗證。
//! - 端點是否支援 `max_tokens`／`temperature` 由各實作決定，無效值會被忽略或夾限。

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// HTTP 回應本體上限（避免異常端點耗盡記憶體）。
pub const MAX_LLM_HTTP_RESPONSE_BYTES: usize = 1024 * 1024;
/// HTTP 標頭區塊上限。
pub const MAX_LLM_HTTP_HEADER_BYTES: usize = 16 * 1024;

/// 預設 `temperature`（`[待確認規格]`：NPC 對話偏向穩定輸出）。
pub const DEFAULT_LLM_TEMPERATURE: f32 = 0.7;
/// 預設 `max_tokens`（`[待確認規格]`）。
pub const DEFAULT_LLM_MAX_TOKENS: u32 = 256;

/// LLM 用戶端錯誤（可安全記錄，不含任何金鑰內容）。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LlmClientError {
    /// 尚未設定端點（預設停用狀態）。
    #[error("LLM 端點未設定")]
    Unconfigured,
    /// 不支援的 URL 協定（`https` 需要額外 TLS 依賴，待確認）。
    #[error("不支援的 LLM 端點協定：{scheme}")]
    UnsupportedScheme {
        /// 原始協定字串（例如 `https`）。
        scheme: String,
    },
    /// 端點或設定格式無效。
    #[error("LLM 端點格式無效：{reason}")]
    InvalidEndpoint {
        /// 失敗原因。
        reason: String,
    },
    /// TCP 連線失敗。
    #[error("LLM 連線失敗：{reason}")]
    ConnectFailed {
        /// 失敗原因。
        reason: String,
    },
    /// 傳輸階段失敗（寫入或讀取）。
    #[error("LLM 傳輸失敗：{reason}")]
    Transport {
        /// 失敗原因。
        reason: String,
    },
    /// 端點回傳非 2xx 狀態碼。
    #[error("LLM 端點回傳 HTTP 狀態 {status}")]
    HttpStatus {
        /// HTTP 狀態碼。
        status: u16,
    },
    /// 回應本體超過上限。
    #[error("LLM 回應超過 {limit} 位元組上限")]
    ResponseTooLarge {
        /// 上限位元組數。
        limit: usize,
    },
    /// 回應格式錯誤（無法解析或缺少必要欄位）。
    #[error("LLM 回應格式錯誤：{reason}")]
    MalformedResponse {
        /// 失敗原因。
        reason: String,
    },
}

impl LlmClientError {
    /// 是否屬於「基礎設施層級」故障，可直接對應熔斷器的開啟條件。
    pub fn is_infrastructure_failure(&self) -> bool {
        matches!(
            self,
            Self::Unconfigured | Self::ConnectFailed { .. } | Self::Transport { .. }
        )
    }
}

/// 送交 HTTP 用戶端的提示詞（已組裝完成的 system／user 訊息）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmPrompt {
    system: String,
    user: String,
}

impl LlmPrompt {
    /// 建立提示詞；空字串會被正規化為單一空白以避免送出畸形內容。
    pub fn new(system: impl Into<String>, user: impl Into<String>) -> Self {
        Self {
            system: normalize_message(system.into()),
            user: normalize_message(user.into()),
        }
    }

    /// system 訊息內容。
    pub fn system(&self) -> &str {
        self.system.as_str()
    }

    /// user 訊息內容。
    pub fn user(&self) -> &str {
        self.user.as_str()
    }
}

fn normalize_message(raw: String) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        " ".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 傳輸層介面：任何實作皆必須是非阻塞、可被呼叫端 `timeout` 取消。
///
/// 以 `Pin<Box<dyn Future>>` 回傳，方便 Worker 以 `Arc<dyn LlmHttpClient>`
/// 持有並在測試注入 Mock。
pub trait LlmHttpClient: Send + Sync {
    /// 送出一次 chat completion 請求，回傳模型輸出的純文字內容。
    fn complete<'a>(
        &'a self,
        prompt: LlmPrompt,
    ) -> Pin<Box<dyn Future<Output = Result<String, LlmClientError>> + Send + 'a>>;
}

/// 未設定端點時的安全預設實作：一律回傳 [`LlmClientError::Unconfigured`]。
#[derive(Debug, Default, Clone, Copy)]
pub struct UnconfiguredLlmClient;

impl LlmHttpClient for UnconfiguredLlmClient {
    fn complete<'a>(
        &'a self,
        _prompt: LlmPrompt,
    ) -> Pin<Box<dyn Future<Output = Result<String, LlmClientError>> + Send + 'a>> {
        Box::pin(async { Err(LlmClientError::Unconfigured) })
    }
}

/// OpenAI-Compatible 端點設定。
///
/// `base_url` 需指向 API 根路徑（例如 `http://127.0.0.1:11434/v1`），
/// 實際請求路徑固定為 `{base_url}/chat/completions`。
#[derive(Debug, Clone, PartialEq)]
pub struct LlmClientConfig {
    base_url: String,
    model: String,
    api_key: Option<String>,
    temperature: f32,
    max_tokens: u32,
}

impl LlmClientConfig {
    /// 建立設定；`base_url`／`model` 不可為空白。
    pub fn new(
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Result<Self, LlmClientError> {
        let base_url = base_url.into().trim().to_string();
        if base_url.is_empty() {
            return Err(LlmClientError::InvalidEndpoint {
                reason: "base_url 不可為空".to_string(),
            });
        }
        let model = model.into().trim().to_string();
        if model.is_empty() {
            return Err(LlmClientError::InvalidEndpoint {
                reason: "model 不可為空".to_string(),
            });
        }
        Ok(Self {
            base_url,
            model,
            api_key: None,
            temperature: DEFAULT_LLM_TEMPERATURE,
            max_tokens: DEFAULT_LLM_MAX_TOKENS,
        })
    }

    /// 設定 API 金鑰（`[待確認規格]`：暫以 `Authorization: Bearer` 送出）。
    pub fn with_api_key(mut self, api_key: impl Into<String>) -> Self {
        let key = api_key.into();
        let trimmed = key.trim();
        self.api_key = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        self
    }

    /// 設定 `temperature`；非有限值或越界一律夾限至 `0.0..=2.0`。
    pub fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = if temperature.is_finite() {
            temperature.clamp(0.0, 2.0)
        } else {
            DEFAULT_LLM_TEMPERATURE
        };
        self
    }

    /// 設定 `max_tokens`；`0` 會回退為預設值。
    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = if max_tokens == 0 {
            DEFAULT_LLM_MAX_TOKENS
        } else {
            max_tokens.min(4096)
        };
        self
    }

    /// API 根路徑。
    pub fn base_url(&self) -> &str {
        self.base_url.as_str()
    }

    /// 模型名稱。
    pub fn model(&self) -> &str {
        self.model.as_str()
    }

    /// 是否已設定 API 金鑰。
    pub fn has_api_key(&self) -> bool {
        self.api_key.is_some()
    }

    /// `temperature`。
    pub fn temperature(&self) -> f32 {
        self.temperature
    }

    /// `max_tokens`。
    pub fn max_tokens(&self) -> u32 {
        self.max_tokens
    }
}

impl fmt::Display for LlmClientConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LlmClientConfig")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("has_api_key", &self.api_key.is_some())
            .finish()
    }
}

/// 解析後的 HTTP 端點（僅 `http`）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct HttpEndpoint {
    host: String,
    port: u16,
    path: String,
}

impl HttpEndpoint {
    fn host_header(&self) -> String {
        if self.port == 80 {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

fn parse_http_endpoint(base_url: &str) -> Result<HttpEndpoint, LlmClientError> {
    let (scheme, rest) = match base_url.split_once("://") {
        Some((scheme, rest)) => (scheme.to_ascii_lowercase(), rest),
        None => {
            return Err(LlmClientError::InvalidEndpoint {
                reason: "缺少 http:// 協定前綴".to_string(),
            });
        }
    };
    if scheme != "http" {
        return Err(LlmClientError::UnsupportedScheme { scheme });
    }

    let rest = rest.trim_end_matches('/');
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (rest, String::new()),
    };
    if authority.is_empty() {
        return Err(LlmClientError::InvalidEndpoint {
            reason: "缺少主機名稱".to_string(),
        });
    }

    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => {
            let port = port
                .parse::<u16>()
                .map_err(|_| LlmClientError::InvalidEndpoint {
                    reason: format!("連接埠無效：{port}"),
                })?;
            (host.to_string(), port)
        }
        None => (authority.to_string(), 80),
    };
    if host.is_empty() {
        return Err(LlmClientError::InvalidEndpoint {
            reason: "缺少主機名稱".to_string(),
        });
    }

    Ok(HttpEndpoint {
        host,
        port,
        path: format!("{path}/chat/completions"),
    })
}

/// 內建 OpenAI-Compatible 用戶端（最小 HTTP/1.1 實作，無額外依賴）。
#[derive(Debug, Clone)]
pub struct OpenAiCompatibleClient {
    config: LlmClientConfig,
    endpoint: HttpEndpoint,
}

impl OpenAiCompatibleClient {
    /// 建立用戶端；`base_url` 必須是合法的 `http://` 端點。
    pub fn new(config: LlmClientConfig) -> Result<Self, LlmClientError> {
        let endpoint = parse_http_endpoint(config.base_url())?;
        Ok(Self { config, endpoint })
    }

    /// 目前設定。
    pub fn config(&self) -> &LlmClientConfig {
        &self.config
    }

    /// 送出 chat completion 並回傳模型輸出內容。
    pub async fn complete_text(&self, prompt: LlmPrompt) -> Result<String, LlmClientError> {
        let body = self.build_request_body(&prompt);
        let raw = self.post_json(&body).await?;
        extract_chat_content(&raw)
    }

    fn build_request_body(&self, prompt: &LlmPrompt) -> Vec<u8> {
        let body = serde_json::json!({
            "model": &self.config.model,
            "messages": [
                { "role": "system", "content": prompt.system() },
                { "role": "user", "content": prompt.user() },
            ],
            "temperature": self.config.temperature,
            "max_tokens": self.config.max_tokens,
            "stream": false,
        });
        body.to_string().into_bytes()
    }

    async fn post_json(&self, body: &[u8]) -> Result<Vec<u8>, LlmClientError> {
        let mut stream = TcpStream::connect((self.endpoint.host.as_str(), self.endpoint.port))
            .await
            .map_err(|error| LlmClientError::ConnectFailed {
                reason: error.to_string(),
            })?;

        let auth_header = match self.config.api_key.as_deref() {
            Some(key) => format!("Authorization: Bearer {key}\r\n"),
            None => String::new(),
        };
        let head = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{}",
            self.endpoint.path,
            self.endpoint.host_header(),
            body.len(),
            auth_header,
        );
        stream
            .write_all(head.as_bytes())
            .await
            .map_err(|error| LlmClientError::Transport {
                reason: error.to_string(),
            })?;
        stream
            .write_all(body)
            .await
            .map_err(|error| LlmClientError::Transport {
                reason: error.to_string(),
            })?;
        stream
            .flush()
            .await
            .map_err(|error| LlmClientError::Transport {
                reason: error.to_string(),
            })?;

        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let read =
                stream
                    .read(&mut chunk)
                    .await
                    .map_err(|error| LlmClientError::Transport {
                        reason: error.to_string(),
                    })?;
            if read == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..read]);
            if raw.len() > MAX_LLM_HTTP_RESPONSE_BYTES {
                return Err(LlmClientError::ResponseTooLarge {
                    limit: MAX_LLM_HTTP_RESPONSE_BYTES,
                });
            }
        }
        if raw.is_empty() {
            return Err(LlmClientError::MalformedResponse {
                reason: "端點未回傳任何內容".to_string(),
            });
        }
        Ok(raw)
    }
}

impl LlmHttpClient for OpenAiCompatibleClient {
    fn complete<'a>(
        &'a self,
        prompt: LlmPrompt,
    ) -> Pin<Box<dyn Future<Output = Result<String, LlmClientError>> + Send + 'a>> {
        Box::pin(self.complete_text(prompt))
    }
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn malformed(reason: impl Into<String>) -> LlmClientError {
    LlmClientError::MalformedResponse {
        reason: reason.into(),
    }
}

fn parse_status_line(line: &str) -> Result<u16, LlmClientError> {
    let mut parts = line.split_whitespace();
    let version = parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/") {
        return Err(malformed(format!("狀態行格式無效：{line}")));
    }
    parts
        .next()
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| malformed(format!("狀態行缺少狀態碼：{line}")))
}

/// 解析 HTTP 回應標頭並取出本體（支援 `Content-Length` 與 `chunked`）。
fn parse_http_response(raw: &[u8]) -> Result<(u16, Vec<u8>), LlmClientError> {
    let header_end =
        find_subsequence(raw, b"\r\n\r\n").ok_or_else(|| malformed("缺少 HTTP 標頭結束符"))?;
    if header_end > MAX_LLM_HTTP_HEADER_BYTES {
        return Err(malformed("HTTP 標頭過長"));
    }
    let head = std::str::from_utf8(&raw[..header_end])
        .map_err(|error| malformed(format!("HTTP 標頭非 UTF-8：{error}")))?;

    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or_else(|| malformed("缺少狀態行"))?;
    let status = parse_status_line(status_line)?;

    let mut chunked = false;
    let mut content_length = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        match name.trim().to_ascii_lowercase().as_str() {
            "transfer-encoding" if value.to_ascii_lowercase().contains("chunked") => {
                chunked = true;
            }
            "content-length" => content_length = value.trim().parse::<usize>().ok(),
            _ => {}
        }
    }

    let body = &raw[header_end + 4..];
    let body = if chunked {
        decode_chunked(body)?
    } else if let Some(length) = content_length {
        if body.len() < length {
            return Err(malformed("HTTP 本體長度不足"));
        }
        body[..length].to_vec()
    } else {
        body.to_vec()
    };
    Ok((status, body))
}

/// 解碼 chunked 本體；格式錯誤一律回傳 [`LlmClientError::MalformedResponse`]。
fn decode_chunked(input: &[u8]) -> Result<Vec<u8>, LlmClientError> {
    let mut decoded = Vec::new();
    let mut rest = input;
    loop {
        let line_end =
            find_subsequence(rest, b"\r\n").ok_or_else(|| malformed("chunk 長度行未結束"))?;
        let size_line = std::str::from_utf8(&rest[..line_end])
            .map_err(|error| malformed(format!("chunk 長度行非 UTF-8：{error}")))?;
        let size_text = size_line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| malformed(format!("chunk 長度無效：{size_text}")))?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            return Ok(decoded);
        }
        if rest.len() < size + 2 {
            return Err(malformed("chunk 資料不完整"));
        }
        decoded.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
        if decoded.len() > MAX_LLM_HTTP_RESPONSE_BYTES {
            return Err(LlmClientError::ResponseTooLarge {
                limit: MAX_LLM_HTTP_RESPONSE_BYTES,
            });
        }
    }
}

/// 從 chat completion 回應取出 `choices[0].message.content`。
fn extract_chat_content(raw: &[u8]) -> Result<String, LlmClientError> {
    let (status, body) = parse_http_response(raw)?;
    if !(200..300).contains(&status) {
        return Err(LlmClientError::HttpStatus { status });
    }
    let value: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|error| malformed(format!("回應不是合法 JSON：{error}")))?;

    if let Some(error) = value.get("error") {
        return Err(malformed(format!("端點回報錯誤：{error}")));
    }

    let choices = value
        .get("choices")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| malformed("缺少 choices 陣列"))?;
    let content = choices
        .first()
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| malformed("缺少 choices[0].message.content"))?;

    let content = content.trim();
    if content.is_empty() {
        return Err(malformed("choices[0].message.content 為空"));
    }
    Ok(content.to_string())
}

/// 提供給 Worker 的傳輸層別名，便於日後替換實作。
pub type SharedLlmClient = std::sync::Arc<dyn LlmHttpClient>;

/// 方便上層以「未設定即停用」語意建立共用用戶端。
pub fn unconfigured_shared_client() -> SharedLlmClient {
    std::sync::Arc::new(UnconfiguredLlmClient)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_response(content: &str) -> Vec<u8> {
        let body = serde_json::json!({
            "choices": [
                { "message": { "role": "assistant", "content": content } }
            ]
        })
        .to_string();
        let mut raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        raw.extend_from_slice(body.as_bytes());
        raw
    }

    #[test]
    fn endpoint_parsing_supports_http_only() {
        let endpoint = parse_http_endpoint("http://127.0.0.1:11434/v1/").expect("端點應合法");
        assert_eq!(endpoint.host, "127.0.0.1");
        assert_eq!(endpoint.port, 11434);
        assert_eq!(endpoint.path, "/v1/chat/completions");
        assert_eq!(endpoint.host_header(), "127.0.0.1:11434");

        let default_port = parse_http_endpoint("http://localhost").expect("端點應合法");
        assert_eq!(default_port.port, 80);
        assert_eq!(default_port.path, "/chat/completions");
        assert_eq!(default_port.host_header(), "localhost");
    }

    #[test]
    fn https_endpoint_is_rejected_without_tls_dependency() {
        let error = parse_http_endpoint("https://api.example.com/v1").expect_err("應拒絕 https");
        assert_eq!(
            error,
            LlmClientError::UnsupportedScheme {
                scheme: "https".to_string()
            }
        );
    }

    #[test]
    fn invalid_endpoint_shapes_are_rejected() {
        assert!(parse_http_endpoint("api.example.com/v1").is_err());
        assert!(parse_http_endpoint("http:///v1").is_err());
        assert!(parse_http_endpoint("http://host:not-a-port/v1").is_err());
    }

    #[test]
    fn extracts_content_from_minimal_response() {
        let raw = sample_response(r#"{"dialog":"hi"}"#);
        let content = extract_chat_content(&raw).expect("應可取用內容");
        assert_eq!(content, r#"{"dialog":"hi"}"#);
    }

    #[test]
    fn chunked_response_is_decoded() {
        let body = "{\"choices\":[{\"message\":{\"content\":\"hola\"}}]}";
        let mut raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        for chunk in body.as_bytes().chunks(10) {
            raw.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
            raw.extend_from_slice(chunk);
            raw.extend_from_slice(b"\r\n");
        }
        raw.extend_from_slice(b"0\r\n\r\n");
        let content = extract_chat_content(&raw).expect("chunked 應可解析");
        assert_eq!(content, "hola");
    }

    #[test]
    fn non_2xx_status_is_reported() {
        let raw = b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n";
        let error = extract_chat_content(raw).expect_err("應回報狀態碼");
        assert_eq!(error, LlmClientError::HttpStatus { status: 503 });
    }

    #[test]
    fn malformed_body_is_rejected_without_panic() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nnope!";
        assert!(extract_chat_content(raw).is_err());

        let raw = sample_response("   ");
        assert!(extract_chat_content(&raw).is_err());

        let raw = b"HTTP/1.1 200 OK\r\n\r\n";
        assert!(extract_chat_content(raw).is_err());
    }

    #[test]
    fn request_body_is_openai_compatible() {
        let config = LlmClientConfig::new("http://127.0.0.1:8000/v1", "test-model")
            .expect("設定應合法")
            .with_temperature(f32::NAN)
            .with_max_tokens(0);
        let client = OpenAiCompatibleClient::new(config).expect("用戶端應可建立");
        let body = client.build_request_body(&LlmPrompt::new("sys", "user"));
        let value: serde_json::Value = serde_json::from_slice(&body).expect("應為合法 JSON");
        assert_eq!(value["model"], "test-model");
        assert_eq!(value["messages"][0]["role"], "system");
        assert_eq!(value["messages"][1]["content"], "user");
        assert_eq!(value["stream"], false);
        assert!((value["temperature"].as_f64().unwrap_or_default() - 0.7).abs() < 1e-6);
        assert_eq!(value["max_tokens"], DEFAULT_LLM_MAX_TOKENS);
    }

    #[test]
    fn config_rejects_empty_fields() {
        assert!(LlmClientConfig::new("", "m").is_err());
        assert!(LlmClientConfig::new("http://host", "").is_err());
    }

    #[test]
    fn unconfigured_client_always_degrades() {
        let client = UnconfiguredLlmClient;
        let error = futures::executor::block_on(client.complete(LlmPrompt::new("a", "b")))
            .expect_err("未設定應失敗");
        assert_eq!(error, LlmClientError::Unconfigured);
        assert!(error.is_infrastructure_failure());
    }
}
