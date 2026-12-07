//! Mistral chat-completion adapter for the language model port.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::Duration;

use anyhow::Context;
use serde::Deserialize;

use crate::language_model::{CallPurpose, ChatRequest, LanguageModel};
use crate::token_usage::{TokenUsage, UsageLedger};

const API_URL: &str = "https://api.mistral.ai/v1/chat/completions";
const MAX_REQUEST_ATTEMPTS: usize = 3;
const RETRY_DELAY_MILLIS: u64 = 250;

/// Maximum duration of one Mistral API request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum duration of one long request.
///
/// A long request is one to a model that reasons before answering, or one with
/// a large input such as the synthesis, which reads every specialist report
/// plus the whole batch diff.
const LONG_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// Mistral chat-completion API adapter for the [`LanguageModel`] port.
pub struct MistralHttp {
    client: reqwest::Client,
    api_key: String,
    endpoint: String,
    usage: UsageLedger,
}

impl MistralHttp {
    /// Returns the tokens billed so far, keyed by requested model.
    #[must_use]
    pub fn usage(&self) -> BTreeMap<String, TokenUsage> {
        self.usage.snapshot()
    }

    /// Builds the adapter with the production endpoint and request timeout.
    ///
    /// # Errors
    ///
    /// Returns an error when the HTTP client cannot be built.
    pub fn new(api_key: String) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent("ai-review-bot/0.1")
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        Ok(Self {
            client,
            api_key,
            endpoint: API_URL.to_string(),
            usage: UsageLedger::default(),
        })
    }
}

impl LanguageModel for MistralHttp {
    async fn complete(&self, request: &ChatRequest) -> anyhow::Result<String> {
        send_request_to(
            &self.client,
            &self.api_key,
            request,
            &self.usage,
            &self.endpoint,
            request_timeout(request),
        )
        .await
    }
}

/// Returns how long one `request` may last.
///
/// The long bound applies to the synthesis, whose input is large, and to any
/// request asking for reasoning effort, because a reasoning model does not fit
/// in 30 seconds (this broke the synthesis on 2026-11-30). Deriving the second
/// case from the effort keeps one source of truth.
fn request_timeout(request: &ChatRequest) -> Duration {
    if request.purpose == CallPurpose::Synthesis || request.reasoning_effort().is_some() {
        LONG_REQUEST_TIMEOUT
    } else {
        REQUEST_TIMEOUT
    }
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
    /// Kept as raw JSON so a malformed block never fails the whole response.
    #[serde(default)]
    usage: Option<serde_json::Value>,
}

/// Extracts the prompt and completion tokens from a raw usage block.
///
/// Returns `None` unless both counts are present as unsigned integers, so a
/// malformed block is counted as missing instead of failing a billed call.
fn read_usage(usage: Option<&serde_json::Value>) -> Option<(u64, u64)> {
    let usage = usage?;
    let prompt = usage.get("prompt_tokens")?.as_u64()?;
    let completion = usage.get("completion_tokens")?.as_u64()?;
    Some((prompt, completion))
}

#[derive(Deserialize)]
struct Choice {
    message: ChoiceMessage,
}

#[derive(Deserialize)]
struct ChoiceMessage {
    content: MessageContent,
}

/// Assistant message content, which the API returns either as one string or
/// as a list of typed chunks.
///
/// A model that reasons before answering sends its reasoning as `thinking`
/// chunks next to the `text` chunks of the answer. Reading only the string
/// form made every such response fail to parse.
#[derive(Deserialize)]
#[serde(untagged)]
enum MessageContent {
    Text(String),
    Chunks(Vec<ContentChunk>),
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ContentChunk {
    Text {
        text: String,
    },
    #[serde(other)]
    Other,
}

impl MessageContent {
    /// Returns the answer text, joining the text chunks in order and
    /// dropping every other chunk kind.
    fn into_text(self) -> anyhow::Result<String> {
        match self {
            Self::Text(text) => Ok(text),
            Self::Chunks(chunks) => {
                let texts: Vec<String> = chunks
                    .into_iter()
                    .filter_map(|chunk| match chunk {
                        ContentChunk::Text { text } => Some(text),
                        ContentChunk::Other => None,
                    })
                    .collect();
                anyhow::ensure!(!texts.is_empty(), "Mistral returned no text content");
                Ok(texts.concat())
            }
        }
    }
}

/// Sends one chat request, bounded by `timeout` per attempt.
///
/// The bound is set on the request rather than on the client, so it replaces
/// the client default for this call only.
async fn send_request_to(
    client: &reqwest::Client,
    api_key: &str,
    request: &ChatRequest,
    ledger: &UsageLedger,
    endpoint: &str,
    timeout: Duration,
) -> anyhow::Result<String> {
    for attempt in 1..=MAX_REQUEST_ATTEMPTS {
        match client
            .post(endpoint)
            .bearer_auth(api_key)
            .timeout(timeout)
            .json(request)
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => {
                // A success is billed even when its body cannot be read, so the
                // call is recorded without usage rather than dropped in silence.
                let chat: ChatResponse = match response.json().await {
                    Ok(chat) => chat,
                    Err(error) => {
                        ledger.record(&request.model, None);
                        return Err(error).context("failed to parse Mistral API response");
                    }
                };
                ledger.record(&request.model, read_usage(chat.usage.as_ref()));
                return chat
                    .choices
                    .into_iter()
                    .next()
                    .context("Mistral returned no choices")?
                    .message
                    .content
                    .into_text();
            }
            Ok(response) => {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                if is_retryable_status(status) && attempt < MAX_REQUEST_ATTEMPTS {
                    eprintln!(
                        "warning: Mistral API returned {status}; retrying request {attempt}/{MAX_REQUEST_ATTEMPTS}"
                    );
                    wait_before_retry(attempt).await;
                    continue;
                }
                anyhow::bail!("Mistral API error {status}: {body}");
            }
            Err(error)
                if attempt < MAX_REQUEST_ATTEMPTS
                    && (!error.is_timeout() || should_retry_timeout(timeout)) =>
            {
                eprintln!(
                    "warning: Mistral API request failed: {}; retrying request {attempt}/{MAX_REQUEST_ATTEMPTS}",
                    describe_error_chain(&error)
                );
                wait_before_retry(attempt).await;
            }
            Err(error) => return Err(error).context("failed to reach Mistral API"),
        }
    }

    unreachable!("the request loop either returns a response or an error")
}

/// Renders an error followed by every source beneath it.
///
/// A transport error displays only its outer message, so a timeout used to
/// read as a bare "error sending request" with the actual cause hidden.
fn describe_error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut description = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let _ = write!(description, ": {cause}");
        source = cause.source();
    }
    description
}

fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

/// Tells whether a request that timed out after `timeout` may be sent again.
///
/// A call that already waited the long bound would likely wait it again, and
/// each attempt of a reasoning call is billed. Not retrying it drops the worst
/// case per call from about 6 minutes to 2.
fn should_retry_timeout(timeout: Duration) -> bool {
    timeout < LONG_REQUEST_TIMEOUT
}

async fn wait_before_retry(attempt: usize) {
    let delay = Duration::from_millis(RETRY_DELAY_MILLIS * attempt as u64);
    tokio::time::sleep(delay).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::language_model::{ReasoningEffort, ResponseFormat};
    use crate::types::{Agent, Lens};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const SUCCESS_RESPONSE: &str = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: 42\r\n\r\n{\"choices\":[{\"message\":{\"content\":\"ok\"}}]}";
    const TOO_MANY_REQUESTS_RESPONSE: &str =
        "HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
    const SERVER_ERROR_RESPONSE: &str =
        "HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
    const UNAUTHORIZED_RESPONSE: &str =
        "HTTP/1.1 401 Unauthorized\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";

    async fn response_server(
        responses: Vec<&'static str>,
    ) -> (String, tokio::task::JoinHandle<usize>) {
        delayed_response_server(Duration::ZERO, responses).await
    }

    async fn delayed_response_server(
        delay: Duration,
        responses: Vec<&'static str>,
    ) -> (String, tokio::task::JoinHandle<usize>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let address = listener.local_addr().expect("read test server address");
        let server = tokio::spawn(async move {
            let mut request_count = 0;
            for response in responses {
                let Ok(Ok((mut stream, _))) =
                    tokio::time::timeout(Duration::from_secs(2), listener.accept()).await
                else {
                    break;
                };
                let mut request = [0_u8; 4_096];
                let _bytes_read = stream.read(&mut request).await.expect("read test request");
                tokio::time::sleep(delay).await;
                stream
                    .write_all(response.as_bytes())
                    .await
                    .expect("write test response");
                stream.shutdown().await.expect("close test response");
                request_count += 1;
            }
            request_count
        });
        (format!("http://{address}"), server)
    }

    fn test_request() -> ChatRequest {
        ChatRequest {
            purpose: CallPurpose::Analysis,
            model: "test".to_string(),
            messages: Vec::new(),
            response_format: ResponseFormat {
                kind: "json_object",
            },
            temperature: 0.0,
            reasoning_effort: None,
        }
    }

    #[tokio::test]
    async fn retries_a_transient_response_before_returning_success() {
        let (endpoint, server) = response_server(vec![
            SERVER_ERROR_RESPONSE,
            TOO_MANY_REQUESTS_RESPONSE,
            SUCCESS_RESPONSE,
        ])
        .await;
        let response = send_request_to(
            &reqwest::Client::new(),
            "key",
            &test_request(),
            &UsageLedger::default(),
            &endpoint,
            REQUEST_TIMEOUT,
        )
        .await
        .expect("retry succeeds");

        assert_eq!(response, "ok");
        assert_eq!(server.await.expect("test server joins"), 3);
    }

    #[tokio::test]
    async fn does_not_retry_an_authentication_failure() {
        let (endpoint, server) =
            response_server(vec![UNAUTHORIZED_RESPONSE, SUCCESS_RESPONSE]).await;
        let result = send_request_to(
            &reqwest::Client::new(),
            "key",
            &test_request(),
            &UsageLedger::default(),
            &endpoint,
            REQUEST_TIMEOUT,
        )
        .await;

        assert!(result.is_err());
        assert_eq!(server.await.expect("test server joins"), 1);
    }

    #[tokio::test]
    async fn stops_after_the_bounded_number_of_transient_failures() {
        let (endpoint, server) = response_server(vec![
            SERVER_ERROR_RESPONSE,
            SERVER_ERROR_RESPONSE,
            SERVER_ERROR_RESPONSE,
        ])
        .await;
        let result = send_request_to(
            &reqwest::Client::new(),
            "key",
            &test_request(),
            &UsageLedger::default(),
            &endpoint,
            REQUEST_TIMEOUT,
        )
        .await;

        assert!(result.is_err());
        assert_eq!(
            server.await.expect("test server joins"),
            MAX_REQUEST_ATTEMPTS
        );
    }

    #[test]
    fn retries_transient_responses_but_not_authentication_failures() {
        assert!(is_retryable_status(reqwest::StatusCode::TOO_MANY_REQUESTS));
        assert!(is_retryable_status(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR
        ));
        assert!(!is_retryable_status(reqwest::StatusCode::UNAUTHORIZED));
        assert!(!is_retryable_status(reqwest::StatusCode::BAD_REQUEST));
    }

    fn parse_choice_content(response: &str) -> MessageContent {
        let chat: ChatResponse = serde_json::from_str(response).expect("parse chat response");
        chat.choices
            .into_iter()
            .next()
            .expect("one choice")
            .message
            .content
    }

    #[test]
    fn a_string_content_is_read_as_is() {
        let content = parse_choice_content(r#"{"choices":[{"message":{"content":"{\"a\":1}"}}]}"#);
        assert_eq!(content.into_text().expect("text"), r#"{"a":1}"#);
    }

    #[test]
    fn a_chunked_content_keeps_only_its_text_chunks_in_order() {
        let content = parse_choice_content(
            r#"{"choices":[{"message":{"content":[
                {"type":"thinking","thinking":[{"type":"text","text":"IGNORED"}]},
                {"type":"text","text":"{\"a\":"},
                {"type":"text","text":"1}"}
            ]}}]}"#,
        );
        assert_eq!(content.into_text().expect("text"), r#"{"a":1}"#);
    }

    #[test]
    fn a_chunked_content_without_text_is_an_error() {
        let content = parse_choice_content(
            r#"{"choices":[{"message":{"content":[
                {"type":"thinking","thinking":[{"type":"text","text":"only thoughts"}]}
            ]}}]}"#,
        );
        assert!(content.into_text().is_err());
    }

    #[tokio::test]
    async fn a_chunked_response_is_returned_as_its_text() {
        const CHUNKED_RESPONSE: &str = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"choices\":[{\"message\":{\"content\":[{\"type\":\"thinking\",\"thinking\":[{\"type\":\"text\",\"text\":\"hmm\"}]},{\"type\":\"text\",\"text\":\"ok\"}]}}]}";
        let (endpoint, server) = response_server(vec![CHUNKED_RESPONSE]).await;
        let response = send_request_to(
            &reqwest::Client::new(),
            "key",
            &test_request(),
            &UsageLedger::default(),
            &endpoint,
            REQUEST_TIMEOUT,
        )
        .await
        .expect("a chunked content is accepted");

        assert_eq!(response, "ok");
        assert_eq!(server.await.expect("test server joins"), 1);
    }

    #[tokio::test]
    async fn a_request_timeout_overrides_the_shorter_client_default() {
        let (endpoint, server) =
            delayed_response_server(Duration::from_millis(400), vec![SUCCESS_RESPONSE]).await;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(100))
            .build()
            .expect("build test client");
        let response = send_request_to(
            &client,
            "key",
            &test_request(),
            &UsageLedger::default(),
            &endpoint,
            Duration::from_secs(5),
        )
        .await
        .expect("the per request timeout leaves room for the slow response");

        assert_eq!(response, "ok");
        assert_eq!(server.await.expect("test server joins"), 1);
    }

    #[tokio::test]
    async fn a_timed_out_request_names_the_timeout_as_its_cause() {
        let (endpoint, _server) = delayed_response_server(
            Duration::from_secs(1),
            vec![SUCCESS_RESPONSE; MAX_REQUEST_ATTEMPTS],
        )
        .await;
        let error = send_request_to(
            &reqwest::Client::new(),
            "key",
            &test_request(),
            &UsageLedger::default(),
            &endpoint,
            Duration::from_millis(100),
        )
        .await
        .expect_err("every attempt outlives the request timeout");

        assert!(format!("{error:#}").contains("timed out"));
    }

    #[test]
    fn an_error_description_includes_every_source() {
        let error = anyhow::anyhow!("operation timed out").context("error sending request");
        let description = describe_error_chain(error.as_ref());

        assert_eq!(description, "error sending request: operation timed out");
    }

    fn request_for(purpose: CallPurpose, reasoning_effort: Option<ReasoningEffort>) -> ChatRequest {
        ChatRequest {
            purpose,
            reasoning_effort,
            ..test_request()
        }
    }

    #[test]
    fn long_calls_wait_longer_than_the_prose_calls() {
        assert!(LONG_REQUEST_TIMEOUT > REQUEST_TIMEOUT);
        for purpose in [
            CallPurpose::Analysis,
            CallPurpose::Agent(Agent::Security),
            CallPurpose::Lens(Lens::RealImpact),
        ] {
            assert_eq!(
                request_timeout(&request_for(purpose, Some(ReasoningEffort::Low))),
                LONG_REQUEST_TIMEOUT,
                "{purpose:?}"
            );
        }
        assert_eq!(
            request_timeout(&request_for(CallPurpose::Synthesis, None)),
            LONG_REQUEST_TIMEOUT
        );
        for purpose in [CallPurpose::Product, CallPurpose::Describe] {
            assert_eq!(
                request_timeout(&request_for(purpose, None)),
                REQUEST_TIMEOUT,
                "{purpose:?}"
            );
        }
    }

    #[test]
    fn a_reasoning_request_gets_the_long_timeout_whatever_its_purpose() {
        for purpose in [CallPurpose::Product, CallPurpose::Describe] {
            assert_eq!(
                request_timeout(&request_for(purpose, Some(ReasoningEffort::Low))),
                LONG_REQUEST_TIMEOUT,
                "{purpose:?}"
            );
        }
    }

    #[test]
    fn a_request_that_timed_out_on_the_long_bound_is_not_sent_again() {
        assert!(!should_retry_timeout(LONG_REQUEST_TIMEOUT));
        assert!(should_retry_timeout(REQUEST_TIMEOUT));
    }

    fn adapter_for(endpoint: String) -> MistralHttp {
        MistralHttp {
            client: reqwest::Client::new(),
            api_key: "key".to_string(),
            endpoint,
            usage: UsageLedger::default(),
        }
    }

    fn response_with_body(body: &str) -> &'static str {
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        response.leak()
    }

    const BODY_WITH_USAGE: &str = "{\"choices\":[{\"message\":{\"content\":\"ok\"}}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":5,\"total_tokens\":17}}";

    #[tokio::test]
    async fn a_response_reporting_usage_is_recorded_for_the_requested_model() {
        let (endpoint, _server) = response_server(vec![response_with_body(BODY_WITH_USAGE)]).await;
        let adapter = adapter_for(endpoint);

        adapter
            .complete(&test_request())
            .await
            .expect("the call succeeds");

        let usage = adapter.usage()["test"];
        assert_eq!(usage.calls, 1);
        assert_eq!(usage.prompt_tokens, 12);
        assert_eq!(usage.completion_tokens, 5);
    }

    #[tokio::test]
    async fn an_unreadable_success_is_counted_as_a_call_without_usage() {
        let (endpoint, _server) = response_server(vec![response_with_body("not json")]).await;
        let adapter = adapter_for(endpoint);

        adapter
            .complete(&test_request())
            .await
            .expect_err("an unreadable body is an error");

        let usage = adapter.usage()["test"];
        assert_eq!(
            usage.calls_without_usage, 1,
            "the billed call stays visible"
        );
        assert_eq!(usage.calls, 0);
    }

    #[tokio::test]
    async fn a_response_without_usage_is_counted_as_missing() {
        let (endpoint, _server) = response_server(vec![SUCCESS_RESPONSE]).await;
        let adapter = adapter_for(endpoint);

        adapter
            .complete(&test_request())
            .await
            .expect("the call succeeds");

        let usage = adapter.usage()["test"];
        assert_eq!(usage.calls_without_usage, 1);
        assert_eq!(usage.calls, 0);
    }

    async fn assert_malformed_usage_is_tolerated(usage_json: &str) {
        let body = format!(
            "{{\"choices\":[{{\"message\":{{\"content\":\"ok\"}}}}],\"usage\":{usage_json}}}"
        );
        let (endpoint, _server) = response_server(vec![response_with_body(&body)]).await;
        let adapter = adapter_for(endpoint);

        let text = adapter
            .complete(&test_request())
            .await
            .expect("a malformed usage block never fails the call");

        assert_eq!(text, "ok");
        let usage = adapter.usage()["test"];
        assert_eq!(usage.calls_without_usage, 1);
        assert_eq!(usage.calls, 0);
    }

    #[tokio::test]
    async fn a_usage_block_missing_a_field_is_counted_as_missing() {
        assert_malformed_usage_is_tolerated("{\"prompt_tokens\":12}").await;
    }

    #[tokio::test]
    async fn a_usage_block_with_a_null_field_is_counted_as_missing() {
        assert_malformed_usage_is_tolerated("{\"prompt_tokens\":12,\"completion_tokens\":null}")
            .await;
    }

    #[tokio::test]
    async fn a_usage_block_with_a_non_integer_field_is_counted_as_missing() {
        assert_malformed_usage_is_tolerated("{\"prompt_tokens\":\"12\",\"completion_tokens\":5}")
            .await;
    }

    #[tokio::test]
    async fn a_usage_block_of_another_type_is_counted_as_missing() {
        assert_malformed_usage_is_tolerated("[1,2]").await;
    }

    #[tokio::test]
    async fn failed_attempts_before_a_success_are_not_counted() {
        let (endpoint, _server) = response_server(vec![
            SERVER_ERROR_RESPONSE,
            response_with_body(BODY_WITH_USAGE),
        ])
        .await;
        let adapter = adapter_for(endpoint);

        adapter
            .complete(&test_request())
            .await
            .expect("the retry succeeds");

        assert_eq!(adapter.usage()["test"].calls, 1);
    }

    #[tokio::test]
    async fn a_call_that_never_succeeds_records_no_usage() {
        let (endpoint, _server) = response_server(vec![
            SERVER_ERROR_RESPONSE,
            SERVER_ERROR_RESPONSE,
            SERVER_ERROR_RESPONSE,
        ])
        .await;
        let adapter = adapter_for(endpoint);

        let result = adapter.complete(&test_request()).await;

        assert!(result.is_err());
        assert!(adapter.usage().is_empty());
    }
}
