// Modified for Distill by Samuel Fajreldines, 2026.
//! Minimal Jev HTTP client: one attempt, caller-owned deadline, no body or
//! credential logging.
//!
//! The client is deliberately thin (plan §12.5): it builds the request body
//! from typed questions, sends it with a bearer token resolved *at call time*
//! from a configured environment variable, reads the response body **inside**
//! the deadline (a slow body is a timeout, not a transport error), maps
//! non-2xx onto [`JevError`], and validates that every question came back with
//! an answer of the right type. It never retries and never logs bodies.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::error::{JevError, JevErrorKind};
use super::provider::{
    ChatReply, JevProvider, ReasoningShape, chat_request_body, parse_chat_reply,
    parse_response_metadata,
};
use super::types::{
    AttemptGuard, AttemptObserver, AttemptStatus, JevAnswerSet, Json, Question, QuestionId,
    SystemOneRequest, SystemOneResponse, Usage,
};

/// Fixed OpenRouter endpoint root for production Jev traffic.
pub const DEFAULT_BASE_URL: &str = "https://openrouter.ai/api";
/// OpenRouter alias for the latest Jev model.
pub const DEFAULT_MODEL: &str = "~typesafe/jev-latest";
/// Per-operation deadline (plan §12.5: 10 s, and it must cover the body read).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
/// Environment variable consulted when no resolver is injected.
pub const DEFAULT_API_KEY_ENV: &str = "OPENROUTER_API_KEY";
/// State ceiling for one request (Jev's own budget is 32k tokens for state +
/// longest question; we stop far below it so a request is cheap and focused).
pub const DEFAULT_MAX_STATE_BYTES: usize = 32 * 1024;
/// Hard ceiling for the complete serialized request: the configured state
/// allowance plus one equally bounded question/catalogue allowance.
pub const DEFAULT_MAX_REQUEST_BYTES: usize = DEFAULT_MAX_STATE_BYTES * 2;
/// State allowance for explicitly opted-in OpenRouter long-context requests.
pub const LONG_CONTEXT_MAX_STATE_BYTES: usize = 768 * 1024;
/// Serialized request allowance for long-context state plus typed questions.
pub const LONG_CONTEXT_MAX_REQUEST_BYTES: usize = 1024 * 1024;
/// Minimum deadline for requests carrying the long-context capability header.
pub const LONG_CONTEXT_MIN_TIMEOUT: Duration = Duration::from_secs(30);
/// Completion ceiling for a chat-completions backend: a typed answer is a small
/// JSON object, and a lower ceiling is what keeps a decision call cheap.
pub const DEFAULT_MAX_COMPLETION_TOKENS: u32 = 2_048;
/// Deadline for one catalogue item call, before the caller's own resolution.
pub const DEFAULT_ITEM_BUDGET: Duration =
    Duration::from_millis(distill_tool_types::JEV_DEADLINE_MS);
/// Thinking level a decision call asks for when the configuration does not say.
/// Decision calls are the cheap lane: they must answer fast and cost little, and
/// a lever's own threshold decides what to do with a low-confidence answer.
pub const DEFAULT_REASONING_EFFORT: &str = "low";

/// Resolves the bearer token by environment variable name at call time.
pub type ApiKeyResolver = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Client configuration. `enabled`/endpoint are resolved by the caller from
/// managed/env/user layers only; a project config must not be able to turn this
/// on or repoint it (plan §1.6/I-6).
#[derive(Debug, Clone)]
pub struct JevClientConfig {
    pub base_url: String,
    pub model: String,
    pub timeout: Duration,
    pub api_key_env: String,
    pub max_state_bytes: usize,
    /// Which wire protocol the decision layer speaks (TypeSafe System One, or an
    /// OpenAI-compatible chat endpoint such as OpenRouter).
    pub provider: JevProvider,
    /// How the configured model wants to be told how much to think.
    pub reasoning_shape: ReasoningShape,
    /// Thinking level asked for on the decision call itself (`none` disables).
    pub reasoning_effort: String,
    /// Completion ceiling sent to a chat-completions backend.
    pub max_completion_tokens: u32,
    /// Deadline for one catalogue item call (a lever's own batch), never longer
    /// than `timeout`. The permission actor uses `timeout`; catalogue items sit
    /// on the tool-result path, where the answer is worth less than the wait.
    pub item_budget: Duration,
}

impl Default for JevClientConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_owned(),
            model: DEFAULT_MODEL.to_owned(),
            timeout: DEFAULT_TIMEOUT,
            api_key_env: DEFAULT_API_KEY_ENV.to_owned(),
            max_state_bytes: DEFAULT_MAX_STATE_BYTES,
            provider: JevProvider::OpenRouterDecisions,
            reasoning_shape: ReasoningShape::default(),
            reasoning_effort: DEFAULT_REASONING_EFFORT.to_owned(),
            max_completion_tokens: DEFAULT_MAX_COMPLETION_TOKENS,
            item_budget: DEFAULT_ITEM_BUDGET,
        }
    }
}

impl JevClientConfig {
    /// The endpoint used for one call, with any trailing slash removed.
    pub fn endpoint(&self) -> String {
        format!(
            "{}{}",
            self.base_url.trim_end_matches('/'),
            self.provider.path()
        )
    }
}

/// One configured client. Construction performs no network I/O.
pub struct JevClient {
    http: reqwest::Client,
    config: JevClientConfig,
    key_resolver: ApiKeyResolver,
    observer: Option<AttemptObserver>,
    memo: Arc<std::sync::Mutex<VecDeque<DecisionMemo>>>,
}

/// Successful decisions kept for reuse, most recently used first. Several
/// slots let decisions that alternate within a round (or run concurrently)
/// keep their own entry instead of evicting each other.
const DECISION_MEMO_CAPACITY: usize = 16;

struct DecisionMemo {
    session_id: String,
    key: [u8; 32],
    answers: JevAnswerSet,
}

/// Decision models this client may call: Jev, and Liquid's d1.2 family.
///
/// d1 and d1-ultra stay out: they bill the whole state once per question, so
/// a battery costs a multiple of one request, while d1.2 bills it once per
/// request (`docs/d1.2-decision-results.md`).
pub fn is_decision_model(model: &str) -> bool {
    model.starts_with("~typesafe/jev") || model.starts_with("typesafe/jev") || is_liquid_d12(model)
}

/// `liquid/d1.2`, `liquid/d1.2-ultra` and their dated snapshots. These are
/// also the only models that serve typed field extraction.
pub fn is_liquid_d12(model: &str) -> bool {
    model == "liquid/d1.2" || model.starts_with("liquid/d1.2-")
}

fn env_key_resolver() -> ApiKeyResolver {
    Arc::new(|name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
}

impl JevClient {
    /// Builds a client through the workspace-sanctioned TLS policy builder.
    pub fn new(config: JevClientConfig) -> Result<Self, JevError> {
        Self::with_key_resolver(config, env_key_resolver())
    }

    /// Test seam: injects the credential resolver instead of reading the process
    /// environment (keeps tests hermetic and free of global env mutation).
    pub fn with_key_resolver(
        config: JevClientConfig,
        key_resolver: ApiKeyResolver,
    ) -> Result<Self, JevError> {
        if config.provider != JevProvider::OpenRouterDecisions {
            return Err(JevError::invalid(
                "Jev requires the OpenRouter Decisions provider",
            ));
        }
        if config.api_key_env != DEFAULT_API_KEY_ENV {
            return Err(JevError::invalid("Jev requires OPENROUTER_API_KEY"));
        }
        if !is_decision_model(&config.model) {
            return Err(JevError::invalid(
                "decision model must be a typesafe/jev or liquid/d1.2 model",
            ));
        }
        let production_url = config.base_url.trim_end_matches('/') == DEFAULT_BASE_URL;
        #[cfg(test)]
        let test_url = config.base_url.starts_with("http://127.0.0.1:")
            || config.base_url.starts_with("http://localhost:");
        #[cfg(not(test))]
        let test_url = false;
        if !production_url && !test_url {
            return Err(JevError::invalid(
                "Jev endpoint must use https://openrouter.ai/api",
            ));
        }
        let http = distill_extra_ca::build_reqwest_client(|builder| {
            builder
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(5))
                .pool_idle_timeout(Duration::from_secs(30))
                .user_agent("grok-jev-client")
        })
        .map_err(|e| JevError::transport(format!("http client build failed: {e}")))?;
        Ok(Self {
            http,
            config,
            key_resolver,
            observer: None,
            memo: Arc::new(std::sync::Mutex::new(VecDeque::with_capacity(
                DECISION_MEMO_CAPACITY,
            ))),
        })
    }

    #[cfg(test)]
    pub fn with_test_base_url(
        mut config: JevClientConfig,
        base_url: String,
        key_resolver: ApiKeyResolver,
    ) -> Result<Self, JevError> {
        if !base_url.starts_with("http://127.0.0.1:") && !base_url.starts_with("http://localhost:")
        {
            return Err(JevError::invalid("test Jev endpoint must be localhost"));
        }
        if config.provider != JevProvider::OpenRouterDecisions {
            return Err(JevError::invalid(
                "Jev requires the OpenRouter Decisions provider",
            ));
        }
        config.base_url = base_url;
        Self::with_key_resolver(config, key_resolver)
    }

    /// Clone the transport with a turn-scoped observer. The original cached
    /// client remains observer-free so concurrent sessions cannot cross-wire;
    /// the shared memo is session-qualified by the caller.
    pub fn with_call_observer(&self, observer: AttemptObserver) -> Self {
        Self {
            http: self.http.clone(),
            config: self.config.clone(),
            key_resolver: self.key_resolver.clone(),
            observer: Some(observer),
            memo: self.memo.clone(),
        }
    }

    pub fn config(&self) -> &JevClientConfig {
        &self.config
    }

    /// Whether the configured credential is currently resolvable (never leaks it).
    pub fn credential_present(&self) -> bool {
        (self.key_resolver)(&self.config.api_key_env).is_some()
    }

    /// Reuses a recent successful decision for the same session and exact
    /// descriptor. Only completed, parseable answers are memoized; failed,
    /// rejected, and cancelled attempts always reach [`Self::ask`] and remain
    /// visible to the attempt observer.
    pub async fn ask_memoized(
        &self,
        session_id: &str,
        key: [u8; 32],
        state: &Json,
        questions: &BTreeMap<QuestionId, Question>,
    ) -> Result<JevAnswerSet, JevError> {
        if let Ok(mut memo) = self.memo.lock()
            && let Some(index) = memo
                .iter()
                .position(|memo| memo.session_id == session_id && memo.key == key)
            && let Some(hit) = memo.remove(index)
        {
            let mut answers = hit.answers.clone();
            answers.usage = Usage::default();
            answers.request_id = None;
            answers.latency_ms = 0;
            memo.push_front(hit);
            return Ok(answers);
        }

        let answers = self.ask(state, questions).await?;
        if let Ok(mut memo) = self.memo.lock() {
            // A concurrent ask of the same descriptor may have stored it first.
            memo.retain(|memo| !(memo.session_id == session_id && memo.key == key));
            memo.push_front(DecisionMemo {
                session_id: session_id.to_owned(),
                key,
                answers: answers.clone(),
            });
            memo.truncate(DECISION_MEMO_CAPACITY);
        }
        Ok(answers)
    }

    /// Drops the cached decisions that belong to `session_id` only.
    /// A compaction rewrite can remove evidence from one conversation without
    /// invalidating another session's still-valid decisions.
    pub fn clear_memo_for_session(&self, session_id: &str) {
        let Ok(mut memo) = self.memo.lock() else {
            return;
        };
        memo.retain(|memo| memo.session_id != session_id);
    }

    /// Sends one speculative battery: all questions travel in a single request
    /// (plan item 96 — batching is ~12x cheaper than one call per question).
    pub async fn ask(
        &self,
        state: &Json,
        questions: &BTreeMap<QuestionId, Question>,
    ) -> Result<JevAnswerSet, JevError> {
        self.ask_inner(state, questions, false).await
    }

    /// Sends one typed request with OpenRouter's documented long-context header.
    /// This request alone receives the larger state/body limits and timeout.
    pub async fn ask_long(
        &self,
        state: &Json,
        questions: &BTreeMap<QuestionId, Question>,
    ) -> Result<JevAnswerSet, JevError> {
        self.ask_inner(state, questions, true).await
    }

    async fn ask_inner(
        &self,
        state: &Json,
        questions: &BTreeMap<QuestionId, Question>,
        long_context: bool,
    ) -> Result<JevAnswerSet, JevError> {
        if questions.is_empty() {
            return Err(JevError::invalid("questions must not be empty"));
        }
        for (id, question) in questions {
            question
                .validate()
                .map_err(|e| JevError::invalid(format!("question `{id}`: {}", e.detail())))?;
        }

        let state_bytes = serde_json::to_vec(state)
            .map_err(|e| JevError::invalid(format!("state serialization failed: {e}")))?
            .len();
        let state_limit = if long_context {
            LONG_CONTEXT_MAX_STATE_BYTES
        } else {
            self.config.max_state_bytes
        };
        if state_bytes > state_limit {
            return Err(JevError::invalid(format!(
                "state is {state_bytes} bytes, over the {state_limit} byte ceiling for one request"
            )));
        }

        let body = self.request_body(state, questions)?;
        let request_limit = if long_context {
            LONG_CONTEXT_MAX_REQUEST_BYTES
        } else {
            self.config.max_state_bytes.saturating_mul(2)
        };
        if body.len() > request_limit {
            return Err(JevError::invalid(format!(
                "request is {} bytes, over the {} byte ceiling for one request",
                body.len(),
                request_limit
            )));
        }

        let secret = (self.key_resolver)(&self.config.api_key_env).ok_or_else(|| {
            JevError::invalid(format!(
                "credential env `{}` is unset or empty",
                self.config.api_key_env
            ))
        })?;

        let started = Instant::now();
        let deadline = if long_context {
            self.config.timeout.max(LONG_CONTEXT_MIN_TIMEOUT)
        } else {
            self.config.timeout
        };
        let http = self.http.clone();
        let url = self.config.endpoint();
        let mut attempt_guard = AttemptGuard::new(
            self.observer.as_ref(),
            self.config.model.clone(),
            url.clone(),
            Some(self.config.reasoning_effort.clone()),
        );
        if let Some(guard) = attempt_guard.as_mut() {
            guard.set_applied_effort(super::provider::transmitted_reasoning_effort(
                self.config.provider,
                self.config.reasoning_shape,
                &self.config.reasoning_effort,
                self.config.max_completion_tokens,
            ));
        }

        let (status, request_id, retry_after_ms, bytes) =
            match post_within(&http, &url, &secret, body, deadline, long_context).await {
                Err(_) => {
                    return Err(JevError::timeout(format!(
                        "no complete response within {} ms",
                        deadline.as_millis()
                    ))
                    .redact(&secret));
                }
                Ok(Err(err)) => {
                    if let Some(guard) = attempt_guard.take() {
                        guard.finish(AttemptStatus::Failed);
                    }
                    return Err(err.redact(&secret));
                }
                Ok(Ok(parts)) => parts,
            };
        let latency_ms = started.elapsed().as_millis() as u64;
        let (response_model, response_id, response_usage, response_billing) =
            parse_response_metadata(&bytes);
        if let Some(guard) = attempt_guard.as_mut() {
            guard.set_response(
                response_id.clone().or(request_id.clone()),
                response_model,
                (!response_usage.is_empty()).then_some(response_usage),
            );
            guard.set_billing(response_billing);
        }

        if !status.is_success() {
            if let Some(guard) = attempt_guard.take() {
                guard.finish(AttemptStatus::Failed);
            }
            let parsed: Option<Json> = serde_json::from_slice(&bytes).ok();
            return Err(JevError::from_status(
                status.as_u16(),
                parsed.as_ref(),
                request_id,
                retry_after_ms,
            )
            .redact(&secret));
        }

        match self.parse_reply(&bytes, questions, request_id, latency_ms) {
            Ok(answers) => {
                if let Some(guard) = attempt_guard.take() {
                    guard.finish(AttemptStatus::Completed);
                }
                Ok(answers)
            }
            Err(error) => {
                if let Some(guard) = attempt_guard.take() {
                    guard.finish(AttemptStatus::Rejected);
                }
                Err(error.redact(&secret))
            }
        }
    }

    /// Asks a d1.2 model for typed fields of `state` on the Extractions route.
    /// One attempt inside the client's deadline; every value is checked
    /// against its span (see [`super::extractions`]).
    pub async fn extract(
        &self,
        state: &str,
        fields: &BTreeMap<String, super::extractions::Field>,
    ) -> Result<super::extractions::ExtractionAnswerSet, JevError> {
        use super::extractions::{
            EXTRACTIONS_PATH, ExtractionRequest, MAX_EXTRACTION_STATE_BYTES, MAX_FIELDS,
            read_reply, validate_field_id,
        };
        if !is_liquid_d12(&self.config.model) {
            return Err(JevError::invalid(
                "field extraction is served by liquid/d1.2 models only",
            ));
        }
        if fields.is_empty() || fields.len() > MAX_FIELDS {
            return Err(JevError::invalid(format!(
                "ask between 1 and {MAX_FIELDS} fields"
            )));
        }
        for (id, field) in fields {
            validate_field_id(id)?;
            field
                .validate()
                .map_err(|e| JevError::invalid(format!("field `{id}`: {}", e.detail())))?;
        }
        if state.trim().is_empty() {
            return Err(JevError::invalid("state must not be empty"));
        }
        if state.len() > MAX_EXTRACTION_STATE_BYTES {
            return Err(JevError::invalid(format!(
                "state is {} bytes, over the {MAX_EXTRACTION_STATE_BYTES} byte ceiling for one extraction",
                state.len()
            )));
        }
        let body = serde_json::to_vec(&ExtractionRequest {
            model: &self.config.model,
            state,
            fields: fields
                .iter()
                .map(|(id, field)| (id.as_str(), field.to_json()))
                .collect(),
        })
        .map_err(|e| JevError::invalid(format!("request serialization failed: {e}")))?;
        let secret = (self.key_resolver)(&self.config.api_key_env).ok_or_else(|| {
            JevError::invalid(format!(
                "credential env `{}` is unset or empty",
                self.config.api_key_env
            ))
        })?;
        let url = format!(
            "{}{EXTRACTIONS_PATH}",
            self.config.base_url.trim_end_matches('/')
        );
        let mut attempt_guard = AttemptGuard::new(
            self.observer.as_ref(),
            self.config.model.clone(),
            url.clone(),
            None,
        );
        let started = Instant::now();
        let deadline = self.config.timeout;
        let (status, request_id, retry_after_ms, bytes) =
            match post_within(&self.http, &url, &secret, body, deadline, false).await {
                Err(_) => {
                    return Err(JevError::timeout(format!(
                        "no complete response within {} ms",
                        deadline.as_millis()
                    )));
                }
                Ok(Err(err)) => {
                    if let Some(guard) = attempt_guard.take() {
                        guard.finish(AttemptStatus::Failed);
                    }
                    return Err(err.redact(&secret));
                }
                Ok(Ok(parts)) => parts,
            };
        let latency_ms = started.elapsed().as_millis() as u64;
        let (response_model, response_id, response_usage, response_billing) =
            parse_response_metadata(&bytes);
        if let Some(guard) = attempt_guard.as_mut() {
            guard.set_response(
                response_id.or(request_id.clone()),
                response_model,
                (!response_usage.is_empty()).then_some(response_usage),
            );
            guard.set_billing(response_billing);
        }
        if !status.is_success() {
            if let Some(guard) = attempt_guard.take() {
                guard.finish(AttemptStatus::Failed);
            }
            let parsed: Option<Json> = serde_json::from_slice(&bytes).ok();
            return Err(JevError::from_status(
                status.as_u16(),
                parsed.as_ref(),
                request_id,
                retry_after_ms,
            )
            .redact(&secret));
        }
        let read = read_reply(state, fields, &bytes, request_id, latency_ms);
        if let Some(guard) = attempt_guard.take() {
            guard.finish(if read.is_ok() {
                AttemptStatus::Completed
            } else {
                AttemptStatus::Rejected
            });
        }
        read.map_err(|error| error.redact(&secret))
    }

    /// One request body for the configured provider: the System One envelope, or
    /// the chat-completions rendering of the same typed battery.
    fn request_body(
        &self,
        state: &Json,
        questions: &BTreeMap<QuestionId, Question>,
    ) -> Result<Vec<u8>, JevError> {
        // Both TypeSafe hosts take the typed envelope as it is; only a chat
        // backend needs the questions rendered into a prompt.
        if self.config.provider.speaks_typed_envelope() {
            return serde_json::to_vec(&SystemOneRequest {
                state: state.clone(),
                model: self.config.model.clone(),
                questions: questions.clone(),
            })
            .map_err(|e| JevError::invalid(format!("request serialization failed: {e}")));
        }
        let body = chat_request_body(
            state,
            questions,
            &self.config.model,
            self.config.reasoning_shape,
            &self.config.reasoning_effort,
            self.config.max_completion_tokens,
        )
        .and_then(|body| {
            serde_json::to_vec(&body)
                .map_err(|e| JevError::invalid(format!("request serialization failed: {e}")))
        })?;
        Ok(body)
    }

    /// Turns a 200 body into typed answers, per provider.
    ///
    /// Both halves end on the same contract: a question that came back without a
    /// usable answer is `Invalid`, which the caller treats as fail-defer.
    fn parse_reply(
        &self,
        bytes: &[u8],
        questions: &BTreeMap<QuestionId, Question>,
        request_id: Option<String>,
        latency_ms: u64,
    ) -> Result<JevAnswerSet, JevError> {
        if !self.config.provider.speaks_typed_envelope() {
            let ChatReply {
                model,
                id,
                content,
                usage,
                billing: _,
                truncated,
            } = parse_chat_reply(bytes)?;
            if truncated {
                return Err(JevError::invalid(
                    "answer was cut at the completion ceiling, so it cannot be read",
                ));
            }
            let answers = super::provider::parse_decision_answers(&content, questions)?;
            return Ok(JevAnswerSet {
                model: model.unwrap_or_else(|| self.config.model.clone()),
                answers,
                usage,
                request_id: id.or(request_id),
                latency_ms,
            });
        }

        let parsed: SystemOneResponse = serde_json::from_slice(bytes)
            .map_err(|e| JevError::invalid(format!("malformed 200 response: {e}")))?;

        for (id, question) in questions {
            match (parsed.answers.get(id), question) {
                (None, _) => {
                    return Err(JevError::invalid(format!("missing answer for `{id}`")));
                }
                (Some(answer), Question::Noul { .. }) if answer.kind() != "noul" => {
                    return Err(JevError::invalid(format!(
                        "answer `{id}` is a {} but a noul question was asked",
                        answer.kind()
                    )));
                }
                (Some(answer), Question::Choice { .. }) if answer.kind() != "choice" => {
                    return Err(JevError::invalid(format!(
                        "answer `{id}` is a {} but a choice question was asked",
                        answer.kind()
                    )));
                }
                (Some(answer), Question::Score { .. }) if answer.kind() != "score" => {
                    return Err(JevError::invalid(format!(
                        "answer `{id}` is a {} but a score question was asked",
                        answer.kind()
                    )));
                }
                (Some(_), _) => {}
            }
        }

        Ok(JevAnswerSet {
            model: parsed.model,
            answers: parsed.answers,
            usage: parsed.usage.unwrap_or(Usage::default()),
            // The decisions endpoint reports its id in the body, the direct
            // service in a header: whichever arrived names the call.
            request_id: request_id.or(parsed.id),
            latency_ms,
        })
    }
}

/// Status, request id, `Retry-After` and body of one POST.
pub(super) type PostParts = (reqwest::StatusCode, Option<String>, Option<u64>, Vec<u8>);

/// One attempt; the deadline covers connection, response *and body read*.
pub(super) async fn post_within(
    http: &reqwest::Client,
    url: &str,
    secret: &str,
    body: Vec<u8>,
    deadline: Duration,
    long_context: bool,
) -> Result<Result<PostParts, JevError>, tokio::time::error::Elapsed> {
    let attempt = async {
        let mut request = http
            .post(url)
            .bearer_auth(secret)
            .header(reqwest::header::CONTENT_TYPE, "application/json");
        if long_context {
            request = request.header("TypeSafe-Danger-Zone-Long-Context", "true");
        }
        let response = request
            .body(body)
            .send()
            .await
            .map_err(|e| JevError::transport(format!("request failed: {e}")))?;
        let status = response.status();
        let retry_after_ms = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_retry_after_ms);
        let request_id = response
            .headers()
            .get("x-typesafe-request-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let bytes = response
            .bytes()
            .await
            .map_err(|e| JevError::transport(format!("response body failed: {e}")))?;
        Ok::<_, JevError>((status, request_id, retry_after_ms, bytes.to_vec()))
    };
    tokio::time::timeout(deadline, attempt).await
}

/// Whether the named environment variable currently holds a non-empty value.
/// Used by the TUI badge; it never returns or logs the value itself.
pub fn credential_in_env(env_name: &str) -> bool {
    std::env::var(env_name)
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false)
}

/// Parses `Retry-After` as either delta-seconds or milliseconds spellings used
/// by the vendor (`retry-after-ms` values arrive pre-labeled by the caller).
fn parse_retry_after_ms(value: &str) -> Option<u64> {
    let trimmed = value.trim();
    if let Ok(seconds) = trimmed.parse::<u64>() {
        return Some(seconds.saturating_mul(1000));
    }
    None
}

/// True when the transport-level error kind is worth a log line at debug level.
pub fn is_transport_failure(err: &JevError) -> bool {
    matches!(err.kind(), JevErrorKind::Transport | JevErrorKind::Timeout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use axum::Router;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::post;

    const TEST_KEY: &str = "apikey_test_sentinel_do_not_leak";

    #[derive(Clone)]
    enum StubReply {
        Json(u16, String),
        SleepThenJson(u64, String),
        Redirect(String),
    }

    #[derive(Clone)]
    struct Stub {
        reply: Arc<Mutex<StubReply>>,
        hits: Arc<Mutex<Vec<()>>>,
        seen_auth: Arc<Mutex<Vec<String>>>,
        seen_body: Arc<Mutex<Vec<String>>>,
        seen_long_context: Arc<Mutex<Vec<bool>>>,
    }

    impl Stub {
        fn new(reply: StubReply) -> Self {
            Self {
                reply: Arc::new(Mutex::new(reply)),
                hits: Arc::new(Mutex::new(Vec::new())),
                seen_auth: Arc::new(Mutex::new(Vec::new())),
                seen_body: Arc::new(Mutex::new(Vec::new())),
                seen_long_context: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn hits(&self) -> usize {
            self.hits.lock().expect("stub lock").len()
        }

        fn last_body(&self) -> String {
            self.seen_body
                .lock()
                .expect("stub lock")
                .last()
                .cloned()
                .unwrap_or_default()
        }

        fn last_auth(&self) -> String {
            self.seen_auth
                .lock()
                .expect("stub lock")
                .last()
                .cloned()
                .unwrap_or_default()
        }

        fn set(&self, reply: StubReply) {
            *self.reply.lock().expect("stub lock") = reply;
        }

        fn long_context_headers(&self) -> Vec<bool> {
            self.seen_long_context.lock().expect("stub lock").clone()
        }
    }

    async fn handler(
        State(stub): State<Stub>,
        headers: HeaderMap,
        body: axum::body::Bytes,
    ) -> impl IntoResponse {
        stub.hits.lock().expect("stub lock").push(());
        stub.seen_long_context.lock().expect("stub lock").push(
            headers
                .get("TypeSafe-Danger-Zone-Long-Context")
                .and_then(|v| v.to_str().ok())
                == Some("true"),
        );
        stub.seen_auth.lock().expect("stub lock").push(
            headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned(),
        );
        stub.seen_body
            .lock()
            .expect("stub lock")
            .push(String::from_utf8_lossy(&body).to_string());
        let reply = stub.reply.lock().expect("stub lock").clone();
        match reply {
            StubReply::Json(status, body) => (
                StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                [
                    ("content-type", "application/json"),
                    ("x-typesafe-request-id", "req-stub-1"),
                ],
                body,
            )
                .into_response(),
            StubReply::Redirect(location) => {
                let mut response = (StatusCode::TEMPORARY_REDIRECT, String::new()).into_response();
                response.headers_mut().insert(
                    axum::http::header::LOCATION,
                    axum::http::HeaderValue::from_str(&location).expect("valid location"),
                );
                response
            }
            StubReply::SleepThenJson(ms, body) => {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                (
                    StatusCode::OK,
                    [
                        ("content-type", "application/json"),
                        ("x-typesafe-request-id", "req-stub-slow"),
                    ],
                    body,
                )
                    .into_response()
            }
        }
    }

    async fn spawn_stub(stub: Stub) -> String {
        let app = Router::new()
            .route("/v1/systemone", post(handler))
            .route("/alpha/decisions", post(handler))
            .route("/alpha/extractions", post(handler))
            .route("/chat/completions", post(handler))
            .with_state(stub);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind stub");
        let addr = listener.local_addr().expect("stub addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    fn test_client(base_url: String, timeout: Duration) -> JevClient {
        let config = JevClientConfig {
            base_url: base_url.clone(),
            timeout,
            ..JevClientConfig::default()
        };
        let resolver: ApiKeyResolver = Arc::new(|_| Some(TEST_KEY.to_owned()));
        JevClient::with_test_base_url(config, base_url, resolver).expect("client builds")
    }

    fn ok_body() -> String {
        serde_json::json!({
            "model": "jev-1.13.0",
            "answers": {
                "escapes": {"type": "noul", "noul": 0.15},
                "risk": {"type": "choice", "choice": "routine_build", "confidence": 0.9,
                          "probabilities": {"routine_build": 0.9, "destructive": 0.05, "mutating_local": 0.05}},
                "severity": {"type": "score", "score": 0.4, "confidence": 0.8,
                              "legend": {"0": "none", "1": "minor", "2": "serious"},
                              "probabilities": {"0": 0.6, "1": 0.4, "2": 0.0}}
            },
            "usage": {"input_tokens": 321, "output_tokens": 44}
        })
        .to_string()
    }

    fn sample_questions() -> BTreeMap<QuestionId, Question> {
        let mut questions = BTreeMap::new();
        questions.insert(
            "risk".to_owned(),
            Question::choice(
                "What is the risk class of this command?",
                [
                    ("routine_build".to_owned(), Json::Null),
                    ("mutating_local".to_owned(), Json::Null),
                    ("destructive".to_owned(), Json::Null),
                ]
                .into_iter()
                .collect(),
            )
            .expect("valid choice"),
        );
        questions.insert(
            "escapes".to_owned(),
            Question::noul("Does this action write or delete outside the workspace root?"),
        );
        questions.insert(
            "severity".to_owned(),
            Question::score(
                "How severe would the damage be if this decision were wrong?",
                vec![
                    Json::from("No damage"),
                    Json::from("Minor, recoverable local damage"),
                    Json::from("Serious: data loss or unrecoverable state"),
                ],
            )
            .expect("valid score"),
        );
        questions
    }

    #[tokio::test]
    async fn golden_request_body_matches_the_contract() {
        let stub = Stub::new(StubReply::Json(200, ok_body()));
        let base = spawn_stub(stub.clone()).await;
        let client = test_client(base, Duration::from_secs(5));

        let state = serde_json::json!({
            "proposed_action": {"tool": "bash", "command": "cargo check -p distill-workspace"},
        });
        let answers = client
            .ask(&state, &sample_questions())
            .await
            .expect("call succeeds");

        // Typed answers came back and were validated.
        assert_eq!(answers.choice("risk"), Some("routine_build"));
        assert_eq!(answers.noul("escapes"), Some(0.15));
        assert!((answers.score_normalized("severity").expect("score") - 0.2).abs() < 1e-9);
        assert_eq!(answers.usage.input(), 321);
        assert_eq!(answers.usage.output(), 44);
        assert_eq!(answers.request_id.as_deref(), Some("req-stub-1"));
        assert_eq!(answers.model, "jev-1.13.0");

        // Wire shape (§12.5): state/model/questions with type tags and criteria.
        let body: Json = serde_json::from_str(&stub.last_body()).expect("stub saw JSON");
        assert!(body["state"]["proposed_action"]["command"].is_string());
        assert_eq!(body["model"], "~typesafe/jev-latest");
        assert_eq!(body["questions"]["risk"]["type"], "choice");
        assert!(body["questions"]["risk"]["criteria"].is_object());
        assert_eq!(body["questions"]["escapes"]["type"], "noul");
        assert!(body["questions"]["escapes"].get("criteria").is_none());
        assert_eq!(body["questions"]["severity"]["type"], "score");
        assert_eq!(
            body["questions"]["severity"]["criteria"]
                .as_array()
                .expect("array rubric")
                .len(),
            3
        );
        // The bearer token travelled in the header, never in the body.
        assert!(stub.last_auth().starts_with("Bearer "));
        assert!(!stub.last_body().contains(TEST_KEY));
    }

    #[tokio::test]
    async fn memoized_identical_decisions_use_one_attempt_and_changes_miss() {
        let stub = Stub::new(StubReply::Json(200, ok_body()));
        let base = spawn_stub(stub.clone()).await;
        let client = test_client(base, Duration::from_secs(5));
        let records = Arc::new(Mutex::new(Vec::new()));
        let observed = {
            let records = records.clone();
            client.with_call_observer(Arc::new(move |record| {
                records.lock().expect("record lock").push(record);
            }))
        };
        let state = serde_json::json!({"proposed_action": {"tool": "bash"}});
        let questions = sample_questions();

        let first = observed
            .ask_memoized("session-a", [7; 32], &state, &questions)
            .await
            .expect("first decision succeeds");
        let second = observed
            .ask_memoized("session-a", [7; 32], &state, &questions)
            .await
            .expect("identical decision is reused");
        assert_eq!(
            first.answers, second.answers,
            "reuse preserves the decision"
        );
        assert_eq!(first.usage.input(), 321);
        assert_eq!(second.usage, Usage::default());
        assert_eq!(second.latency_ms, 0);
        assert_eq!(second.request_id, None);
        assert_eq!(stub.hits(), 1, "the memo avoids the second paid request");
        let records = records.lock().expect("record lock");
        assert_eq!(records.len(), 1, "the physical observer sees one attempt");
        assert_eq!(records[0].status, AttemptStatus::Completed);
        assert_eq!(
            records[0].usage.and_then(|usage| usage.input_tokens),
            Some(321)
        );
        drop(records);

        client
            .ask_memoized("session-a", [8; 32], &state, &questions)
            .await
            .expect("a changed descriptor asks again");
        client
            .ask_memoized("session-b", [8; 32], &state, &questions)
            .await
            .expect("a different session is isolated");
        assert_eq!(stub.hits(), 3);
    }

    #[tokio::test]
    async fn clearing_memo_for_one_session_preserves_another() {
        let stub = Stub::new(StubReply::Json(200, ok_body()));
        let base = spawn_stub(stub.clone()).await;
        let client = test_client(base, Duration::from_secs(5));
        let state = serde_json::json!({"a": 1});
        let questions = sample_questions();

        client
            .ask_memoized("session-a", [1; 32], &state, &questions)
            .await
            .expect("session a decision succeeds");
        client
            .ask_memoized("session-b", [2; 32], &state, &questions)
            .await
            .expect("session b decision succeeds");
        assert_eq!(stub.hits(), 2);

        client.clear_memo_for_session("session-a");
        client
            .ask_memoized("session-b", [2; 32], &state, &questions)
            .await
            .expect("session b memo survives session a invalidation");
        assert_eq!(stub.hits(), 2);

        client.clear_memo_for_session("session-b");
        client
            .ask_memoized("session-b", [2; 32], &state, &questions)
            .await
            .expect("session b memo clears when requested");
        assert_eq!(stub.hits(), 3);
    }

    #[tokio::test]
    async fn rejected_memoized_decisions_are_not_reused() {
        let stub = Stub::new(StubReply::Json(200, "{\"model\":\"m\"}".to_owned()));
        let base = spawn_stub(stub.clone()).await;
        let client = test_client(base, Duration::from_secs(5));
        let state = serde_json::json!({"a": 1});
        let questions = sample_questions();

        assert!(
            client
                .ask_memoized("session", [9; 32], &state, &questions)
                .await
                .is_err()
        );
        stub.set(StubReply::Json(200, ok_body()));
        client
            .ask_memoized("session", [9; 32], &state, &questions)
            .await
            .expect("the rejected result was not memoized");
        assert_eq!(stub.hits(), 2);
    }

    /// A round asks the effort (whose state changes every round) and then the
    /// model tier (whose state does not). The tier's repeat must not be
    /// evicted by the effort ask in between, or every round pays a request.
    #[tokio::test]
    async fn alternating_decisions_each_keep_their_memo_entry() {
        let stub = Stub::new(StubReply::Json(200, ok_body()));
        let base = spawn_stub(stub.clone()).await;
        let client = test_client(base, Duration::from_secs(5));
        let state = serde_json::json!({"a": 1});
        let questions = sample_questions();

        for round in 0..3u8 {
            client
                .ask_memoized("session", [100 + round; 32], &state, &questions)
                .await
                .expect("effort decision succeeds");
            client
                .ask_memoized("session", [1; 32], &state, &questions)
                .await
                .expect("tier decision succeeds");
        }
        assert_eq!(stub.hits(), 4, "three effort asks and one tier ask");

        client
            .ask_memoized("session", [100; 32], &state, &questions)
            .await
            .expect("an older entry is still held");
        assert_eq!(stub.hits(), 4, "both alternating keys hit");
    }

    /// The memo is bounded: the least recently used entry leaves first, and a
    /// hit refreshes an entry's place.
    #[tokio::test]
    async fn the_memo_evicts_the_least_recently_used_entry_at_capacity() {
        let stub = Stub::new(StubReply::Json(200, ok_body()));
        let base = spawn_stub(stub.clone()).await;
        let client = test_client(base, Duration::from_secs(5));
        let state = serde_json::json!({"a": 1});
        let questions = sample_questions();
        let ask = |key: u8| client.ask_memoized("session", [key; 32], &state, &questions);

        for key in 0..DECISION_MEMO_CAPACITY as u8 {
            ask(key).await.expect("fill the memo");
        }
        assert_eq!(stub.hits(), DECISION_MEMO_CAPACITY);
        // Refresh key 0, so key 1 is now the least recently used.
        ask(0).await.expect("hit");
        assert_eq!(stub.hits(), DECISION_MEMO_CAPACITY);

        ask(DECISION_MEMO_CAPACITY as u8)
            .await
            .expect("one past capacity");
        assert_eq!(stub.hits(), DECISION_MEMO_CAPACITY + 1);
        ask(0).await.expect("the refreshed entry stayed");
        assert_eq!(stub.hits(), DECISION_MEMO_CAPACITY + 1);
        ask(1).await.expect("the least recently used entry left");
        assert_eq!(stub.hits(), DECISION_MEMO_CAPACITY + 2);
    }

    /// The Jev model on OpenRouter is the same contract behind another URL: the
    /// shipped client posts the typed envelope to `/alpha/decisions` and reads
    /// the provider's own completion id out of the body.
    #[tokio::test]
    async fn the_decisions_provider_posts_the_envelope_and_reads_the_body_id() {
        let body = serde_json::json!({
            "model": "typesafe/jev-1.13-20260917",
            "answers": {
                "escapes": {"type": "noul", "noul": 0.17},
                "risk": {"type": "choice", "choice": "routine_build", "confidence": 0.99,
                          "probabilities": {"routine_build": 1.0, "mutating_local": 0.0,
                                            "destructive": 0.0}},
                "severity": {"type": "score", "score": 0.23, "confidence": 0.65,
                              "legend": {"0": "No damage", "1": "Minor",
                                          "2": "Data loss"},
                              "probabilities": {"0": 0.77, "1": 0.23, "2": 0.0}}
            },
            "usage": {"input_tokens": 393, "output_tokens": 77},
            "id": "gen-dec-1789771460-aYLoYIO7TRHU0lewVP1H",
            "provider": "TypeSafe"
        })
        .to_string();
        let stub = Stub::new(StubReply::Json(200, body));
        let base = spawn_stub(stub.clone()).await;
        let config = JevClientConfig {
            base_url: format!("{base}/"),
            model: "~typesafe/jev-latest".to_owned(),
            provider: JevProvider::OpenRouterDecisions,
            ..JevClientConfig::default()
        };
        assert_eq!(
            config.endpoint(),
            format!("{base}/alpha/decisions"),
            "the base's trailing slash does not double up"
        );
        let resolver: ApiKeyResolver = Arc::new(|_| Some(TEST_KEY.to_owned()));
        let client = JevClient::with_test_base_url(config, base, resolver).expect("client builds");
        let answers = client
            .ask(
                &serde_json::json!({"proposed_action": {"tool": "bash"}}),
                &sample_questions(),
            )
            .await
            .expect("the decisions endpoint answers the typed contract");

        assert_eq!(answers.choice("risk"), Some("routine_build"));
        assert_eq!(answers.noul("escapes"), Some(0.17));
        assert_eq!(answers.model, "typesafe/jev-1.13-20260917");
        // A host that sends the request-id header wins; the body id is the
        // fallback for the host that does not (the live decisions run asserts
        // that side, and `SystemOneResponse` is tested for the field itself).
        assert_eq!(answers.request_id.as_deref(), Some("req-stub-1"));
        assert_eq!(answers.usage.input(), 393);

        // The envelope travelled as the contract spells it, not as a prompt.
        let sent: Json = serde_json::from_str(&stub.last_body()).expect("JSON body");
        assert!(sent["state"]["proposed_action"]["tool"].is_string());
        assert_eq!(sent["model"], "~typesafe/jev-latest");
        assert_eq!(sent["questions"]["risk"]["type"], "choice");
        assert!(
            sent.get("messages").is_none(),
            "a typed-envelope host is never sent a chat prompt"
        );
    }

    #[tokio::test]
    async fn status_codes_map_onto_the_taxonomy() {
        let stub = Stub::new(StubReply::Json(200, ok_body()));
        let base = spawn_stub(stub.clone()).await;
        let client = test_client(base, Duration::from_secs(5));
        let state = serde_json::json!({"a": 1});

        for (status, kind) in [
            (400u16, JevErrorKind::Invalid),
            (401, JevErrorKind::Invalid),
            (403, JevErrorKind::Invalid),
            (404, JevErrorKind::Invalid),
            (422, JevErrorKind::Invalid),
            (429, JevErrorKind::RateLimited),
            (500, JevErrorKind::Unavailable),
            (529, JevErrorKind::Unavailable),
        ] {
            stub.set(StubReply::Json(
                status,
                serde_json::json!({"error": {"field_path": "questions.risk.type"}}).to_string(),
            ));
            let err = client
                .ask(&state, &sample_questions())
                .await
                .expect_err("non-2xx must fail");
            assert_eq!(err.kind(), kind, "status {status}");
            assert!(!err.is_retryable(), "hot path never retries");
            if status == 422 {
                assert_eq!(err.field_path(), Some("questions.risk.type"));
            }
        }
    }

    #[tokio::test]
    async fn a_slow_body_is_a_timeout_not_a_transport_error() {
        let stub = Stub::new(StubReply::SleepThenJson(600, ok_body()));
        let base = spawn_stub(stub.clone()).await;
        let client = test_client(base, Duration::from_millis(150));
        let err = client
            .ask(&serde_json::json!({"a": 1}), &sample_questions())
            .await
            .expect_err("deadline must fire");
        assert_eq!(err.kind(), JevErrorKind::Timeout);
        assert!(!err.is_retryable());
    }

    #[tokio::test]
    async fn observer_records_one_cancelled_attempt_when_deadline_drops_request() {
        let stub = Stub::new(StubReply::SleepThenJson(600, ok_body()));
        let base = spawn_stub(stub).await;
        let client = test_client(base, Duration::from_millis(150));
        let records = Arc::new(Mutex::new(Vec::new()));
        let observed = {
            let records = records.clone();
            client.with_call_observer(Arc::new(move |record| {
                records.lock().expect("record lock").push(record);
            }))
        };

        let error = observed
            .ask(&serde_json::json!({"a": 1}), &sample_questions())
            .await
            .expect_err("deadline must fire");
        assert_eq!(error.kind(), JevErrorKind::Timeout);

        let records = records.lock().expect("record lock");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].status, AttemptStatus::Cancelled);
        assert!(records[0].usage.is_none());
    }

    #[tokio::test]
    async fn malformed_200_and_missing_answers_are_invalid() {
        let stub = Stub::new(StubReply::Json(200, "{\"model\":\"m\"}".to_owned()));
        let base = spawn_stub(stub.clone()).await;
        let client = test_client(base, Duration::from_secs(5));
        let err = client
            .ask(&serde_json::json!({"a": 1}), &sample_questions())
            .await
            .expect_err("missing answers must fail");
        assert_eq!(err.kind(), JevErrorKind::Invalid);

        stub.set(StubReply::Json(200, ok_body()));
        let mut questions = sample_questions();
        questions.insert("extra".to_owned(), Question::noul("extra question"));
        let err = client
            .ask(&serde_json::json!({"a": 1}), &questions)
            .await
            .expect_err("unanswered question must fail");
        assert_eq!(err.kind(), JevErrorKind::Invalid);
        assert!(err.detail().contains("extra"));
    }

    #[tokio::test]
    async fn observer_keeps_rejected_response_usage_once() {
        let stub = Stub::new(StubReply::Json(200, ok_body()));
        let base = spawn_stub(stub).await;
        let client = test_client(base, Duration::from_secs(5));
        let records = Arc::new(Mutex::new(Vec::new()));
        let observed = {
            let records = records.clone();
            client.with_call_observer(Arc::new(move |record| {
                records.lock().expect("record lock").push(record);
            }))
        };
        let mut questions = sample_questions();
        questions.insert("extra".to_owned(), Question::noul("extra question"));
        assert!(
            observed
                .ask(&serde_json::json!({"a": 1}), &questions)
                .await
                .is_err()
        );

        let records = records.lock().expect("record lock");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].status, AttemptStatus::Rejected);
        assert_eq!(
            records[0].usage.and_then(|usage| usage.input_tokens),
            Some(321)
        );
        assert!(records[0].endpoint.ends_with("/alpha/decisions"));
        assert_eq!(records[0].applied_effort.as_deref(), Some("absent"));
    }

    #[tokio::test]
    async fn answers_of_the_wrong_type_are_rejected() {
        let swapped = serde_json::json!({
            "model": "jev-1.13.0",
            "answers": {
                "escapes": {"type": "noul", "noul": 0.1},
                "risk": {"type": "noul", "noul": 0.9},
                "severity": {"type": "score", "score": 0.0, "legend": {}, "probabilities": {}},
            },
        })
        .to_string();
        let stub = Stub::new(StubReply::Json(200, swapped));
        let base = spawn_stub(stub.clone()).await;
        let client = test_client(base, Duration::from_secs(5));
        let err = client
            .ask(&serde_json::json!({"a": 1}), &sample_questions())
            .await
            .expect_err("type mismatch must fail");
        assert_eq!(err.kind(), JevErrorKind::Invalid);
        assert!(err.detail().contains("risk"));
    }

    #[tokio::test]
    async fn transport_failure_when_nothing_listens() {
        // Port 1 is reserved and never serves; a refused connection is transport.
        let client = test_client("http://127.0.0.1:1".to_owned(), Duration::from_secs(2));
        let err = client
            .ask(&serde_json::json!({"a": 1}), &sample_questions())
            .await
            .expect_err("connection must fail");
        assert_eq!(err.kind(), JevErrorKind::Transport);
    }

    #[tokio::test]
    async fn a_leaky_server_cannot_put_the_key_in_our_error() {
        let stub = Stub::new(StubReply::Json(
            401,
            serde_json::json!({"error": {"message": format!("bad token {TEST_KEY}")}}).to_string(),
        ));
        let base = spawn_stub(stub.clone()).await;
        let client = test_client(base, Duration::from_secs(5));
        let err = client
            .ask(&serde_json::json!({"a": 1}), &sample_questions())
            .await
            .expect_err("401 must fail");
        let rendered = format!("{err} {err:?}");
        assert!(
            !rendered.contains(TEST_KEY),
            "credential leaked: {rendered}"
        );
    }

    #[test]
    fn production_client_rejects_non_openrouter_config() {
        let resolver: ApiKeyResolver = Arc::new(|_| Some(TEST_KEY.to_owned()));
        let mut config = JevClientConfig::default();
        config.provider = JevProvider::Typesafe;
        assert!(JevClient::with_key_resolver(config, resolver.clone()).is_err());
        let mut config = JevClientConfig::default();
        config.provider = JevProvider::OpenRouter;
        assert!(JevClient::with_key_resolver(config, resolver.clone()).is_err());
        let mut config = JevClientConfig::default();
        config.base_url = "https://api.typesafe.ai".to_owned();
        assert!(JevClient::with_key_resolver(config, resolver.clone()).is_err());
        let mut config = JevClientConfig::default();
        config.api_key_env = "JEV_API_KEY".to_owned();
        assert!(
            JevClient::with_key_resolver(config, resolver.clone()).is_err(),
            "a TypeSafe key never goes to OpenRouter"
        );
        let mut config = JevClientConfig::default();
        config.model = "other-model".to_owned();
        assert!(JevClient::with_key_resolver(config, resolver.clone()).is_err());
        let mut config = JevClientConfig::default();
        config.model = "typesafe/jev-1.14-20261014".to_owned();
        assert!(
            JevClient::with_key_resolver(config, resolver.clone()).is_ok(),
            "a pinned Jev version is accepted"
        );
        for model in [
            "liquid/d1.2",
            "liquid/d1.2-ultra",
            "liquid/d1.2-ultra-20261116",
        ] {
            let mut config = JevClientConfig::default();
            config.model = model.to_owned();
            assert!(
                JevClient::with_key_resolver(config, resolver.clone()).is_ok(),
                "{model} is a decision model"
            );
        }
        // d1 bills the state once per question: a battery would cost a multiple.
        for model in ["liquid/d1", "liquid/d1-ultra", "liquid/d1.20"] {
            let mut config = JevClientConfig::default();
            config.model = model.to_owned();
            assert!(
                JevClient::with_key_resolver(config, resolver.clone()).is_err(),
                "{model} is refused"
            );
        }
    }

    fn extraction_client(base_url: String, model: &str) -> JevClient {
        let config = JevClientConfig {
            base_url: base_url.clone(),
            model: model.to_owned(),
            timeout: Duration::from_secs(5),
            ..JevClientConfig::default()
        };
        let resolver: ApiKeyResolver = Arc::new(|_| Some(TEST_KEY.to_owned()));
        JevClient::with_test_base_url(config, base_url, resolver).expect("client builds")
    }

    /// The extraction request goes to its own route with the documented field
    /// shape, and a value the state does not hold never comes back as found.
    #[tokio::test]
    async fn extraction_posts_fields_and_checks_spans() {
        use super::super::extractions::{Extracted, Field};
        let state = "test result: FAILED. 4 passed; 2 failed\n";
        let reply = serde_json::json!({
            "model": "liquid/d1.2-20261116",
            "answers": {
                "failed": {"type": "number", "value": 2, "span": [31, 32], "p_null": 0.01},
                "url": {"type": "text", "value": "https://made.up", "span": [0, 15]}
            },
            "usage": {"input_tokens": 70, "output_tokens": 0, "cost": 0.0000014},
            "id": "gen-dec-1"
        });
        let stub = Stub::new(StubReply::Json(200, reply.to_string()));
        let base = spawn_stub(stub.clone()).await;
        let client = extraction_client(base, "liquid/d1.2");
        let fields: BTreeMap<String, Field> = [
            (
                "failed".to_owned(),
                Field::Number {
                    instructions: "How many tests failed".into(),
                    null_threshold: 0.5,
                },
            ),
            (
                "url".to_owned(),
                Field::Text {
                    instructions: "The deploy URL".into(),
                    null_threshold: 0.5,
                },
            ),
        ]
        .into();
        let read = client
            .extract(state, &fields)
            .await
            .expect("extraction answers");
        assert!(
            matches!(read.answers["failed"], Extracted::Number { value: Some(v), .. } if v == 2.0)
        );
        assert!(matches!(
            read.answers["url"],
            Extracted::Text {
                value: None,
                dropped: true,
                ..
            }
        ));
        assert_eq!(read.usage.input_tokens, Some(70));
        let sent: serde_json::Value = serde_json::from_str(&stub.last_body()).expect("json body");
        assert_eq!(sent["model"], "liquid/d1.2");
        assert_eq!(sent["state"], state);
        assert_eq!(sent["fields"]["failed"]["type"], "number");
        assert!(
            sent.get("questions").is_none(),
            "the extractions route refuses `questions`"
        );
    }

    #[tokio::test]
    async fn extraction_is_refused_on_jev_before_any_request() {
        use super::super::extractions::Field;
        let stub = Stub::new(StubReply::Json(200, ok_body()));
        let base = spawn_stub(stub.clone()).await;
        let client = test_client(base, Duration::from_secs(1));
        let fields: BTreeMap<String, Field> = [(
            "x".to_owned(),
            Field::TextList {
                instructions: "lines".into(),
            },
        )]
        .into();
        assert!(client.extract("some text", &fields).await.is_err());
        assert_eq!(stub.hits(), 0);
    }

    #[tokio::test]
    async fn redirect_is_not_followed() {
        let stub = Stub::new(StubReply::Redirect("http://127.0.0.1:1/collect".to_owned()));
        let base = spawn_stub(stub.clone()).await;
        let client = test_client(base, Duration::from_secs(5));
        assert!(
            client
                .ask(&serde_json::json!({"a": 1}), &sample_questions())
                .await
                .is_err()
        );
        assert_eq!(stub.hits(), 1);
    }

    #[tokio::test]
    async fn long_context_is_request_scoped_and_has_separate_size_limit() {
        let stub = Stub::new(StubReply::Json(200, ok_body()));
        let base = spawn_stub(stub.clone()).await;
        let client = test_client(base, Duration::from_secs(1));
        let questions = sample_questions();
        let state = serde_json::json!({"context": "x".repeat(40 * 1024)});

        client
            .ask(&serde_json::json!({"small": true}), &questions)
            .await
            .expect("ordinary request accepted");
        client
            .ask_long(&state, &questions)
            .await
            .expect("long state exceeds ordinary limit only");
        assert_eq!(stub.long_context_headers(), vec![false, true]);

        let error = client
            .ask(&state, &questions)
            .await
            .expect_err("ordinary state cap remains unchanged");
        assert_eq!(error.kind(), JevErrorKind::Invalid);
        let oversized =
            serde_json::json!({"context": "x".repeat(LONG_CONTEXT_MAX_STATE_BYTES + 1)});
        let error = client
            .ask_long(&oversized, &questions)
            .await
            .expect_err("long state cap enforced");
        assert_eq!(error.kind(), JevErrorKind::Invalid);
        assert_eq!(stub.hits(), 2, "oversized requests rejected before network");
    }

    #[tokio::test]
    async fn missing_credential_fails_before_any_io() {
        let stub = Stub::new(StubReply::Json(200, ok_body()));
        let base = spawn_stub(stub.clone()).await;
        let config = JevClientConfig {
            base_url: base.clone(),
            ..JevClientConfig::default()
        };
        let resolver: ApiKeyResolver = Arc::new(|_| None);
        let client = JevClient::with_test_base_url(config, base, resolver).expect("client builds");
        assert!(!client.credential_present());
        let err = client
            .ask(&serde_json::json!({"a": 1}), &sample_questions())
            .await
            .expect_err("no credential must fail");
        assert_eq!(err.kind(), JevErrorKind::Invalid);
        assert_eq!(stub.hits(), 0, "no request may leave without a credential");
    }

    #[tokio::test]
    async fn oversized_state_is_rejected_before_any_io() {
        let stub = Stub::new(StubReply::Json(200, ok_body()));
        let base = spawn_stub(stub.clone()).await;
        let mut client = test_client(base, Duration::from_secs(5));
        client.config.max_state_bytes = 32;
        let err = client
            .ask(
                &serde_json::json!({"blob": "x".repeat(200)}),
                &sample_questions(),
            )
            .await
            .expect_err("state ceiling must fail");
        assert_eq!(err.kind(), JevErrorKind::Invalid);
        assert_eq!(stub.hits(), 0, "oversized state must not be sent");
    }

    #[tokio::test]
    async fn oversized_serialized_request_is_rejected_before_any_io() {
        let stub = Stub::new(StubReply::Json(200, ok_body()));
        let base = spawn_stub(stub.clone()).await;
        let client = test_client(base, Duration::from_secs(5));
        let mut questions = sample_questions();
        questions.insert(
            "large".to_owned(),
            Question::noul("x".repeat(DEFAULT_MAX_REQUEST_BYTES)),
        );

        let err = client
            .ask(&serde_json::json!({"a": 1}), &questions)
            .await
            .expect_err("the complete request must have a byte ceiling");
        assert_eq!(err.kind(), JevErrorKind::Invalid);
        assert_eq!(stub.hits(), 0, "oversized request must not be sent");
    }
}
