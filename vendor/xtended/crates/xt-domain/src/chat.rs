//! Chat port of SPEC §4.1 (spec S2a §3.1): streamed generation by an `openai-chat` adapter.

use std::time::Duration;

use crate::ids::TurnId;
use crate::ports::{BoxFut, InstructionSegment};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatRole {
    User,
    Assistant,
}

/// Portable blocks only: no opaque provider state.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

/// A tool offered to the model; `parameters` is a JSON schema.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputContract {
    Text,
    /// Exactly one call of one of `tools`, with tool_choice "required".
    NativeTool,
    /// Visible text then the final ```json block; `response_format` is sent when Some.
    JsonBlock {
        response_format: Option<serde_json::Value>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerateRequest {
    pub turn_id: TurnId,
    /// model_id sent to the endpoint.
    pub model: String,
    pub messages: Vec<ChatMessage>,
    /// The adapter renders them as the system message.
    pub instruction_segments: Vec<InstructionSegment>,
    /// S2a: only the four decision tools (spec §10).
    pub tools: Vec<ToolSpec>,
    pub output_contract: OutputContract,
    pub max_output_tokens: Option<u32>,
    /// step_deadline_s of the profile.
    pub deadline: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Stop,
    ToolCalls,
    Length,
    Filtered,
    Cancelled,
    Error,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
}

impl Usage {
    /// Saturating sum, field by field.
    pub fn add(&mut self, other: &Usage) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
    }

    pub fn is_zero(&self) -> bool {
        self.input_tokens == 0 && self.output_tokens == 0
    }
}

/// One provider failure. `message`: at most 512 bytes, only `error.code`/`error.message` of the body,
/// cleaned of the credential value (spec §6.4). Never carries headers.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct ProviderError {
    pub code: String,
    pub http_status: Option<u16>,
    pub retry_after: Option<Duration>,
    pub message: String,
}

/// Codes the adapters produce when there is no HTTP error body (see the table of index §4.4.4).
pub mod error_codes {
    pub const CONNECT_FAILED: &str = "connect_failed";
    pub const CONNECT_TIMEOUT: &str = "connect_timeout";
    /// Name resolved outside loopback.
    pub const NOT_LOOPBACK: &str = "not_loopback";
    pub const REDIRECT_NOT_FOLLOWED: &str = "redirect_not_followed";
    /// No [DONE].
    pub const STREAM_INCOMPLETE: &str = "stream_incomplete";
    /// data: {"error": …} after the start.
    pub const STREAM_ERROR: &str = "stream_error";
    /// Body or SSE that does not parse.
    pub const BAD_RESPONSE: &str = "bad_response";
    pub const STEP_DEADLINE: &str = "step_deadline";
    pub const NOT_DISCOVERED: &str = "tacinference_not_discovered";
    pub const CREDENTIAL_MISSING: &str = "credential_missing";
    pub const CANCELLED: &str = "cancelled";

    /// Every code above, in the order declared. `tests/chat_d1.rs` reads this module's source and
    /// fails for a code left out.
    pub const ALL: &[&str] = &[
        CONNECT_FAILED,
        CONNECT_TIMEOUT,
        NOT_LOOPBACK,
        REDIRECT_NOT_FOLLOWED,
        STREAM_INCOMPLETE,
        STREAM_ERROR,
        BAD_RESPONSE,
        STEP_DEADLINE,
        NOT_DISCOVERED,
        CREDENTIAL_MISSING,
        CANCELLED,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenerateEvent {
    /// Model reported by the provider.
    Started {
        model: String,
    },
    TextDelta {
        text: String,
    },
    ToolCallStarted {
        index: u32,
        id: String,
        name: String,
    },
    ToolCallDelta {
        index: u32,
        arguments: String,
    },
    /// Closes every started call.
    ToolCallCompleted {
        index: u32,
        id: String,
        name: String,
        arguments: String,
    },
    Usage(Usage),
    Completed {
        reason: FinishReason,
    },
    ProviderError(ProviderError),
}

/// Started first (or ProviderError); the stream ends after Completed or ProviderError (next() → None).
/// Dropping the stream aborts the HTTP request.
pub trait GenerateStream: Send {
    fn next(&mut self) -> BoxFut<'_, Option<GenerateEvent>>;
}

pub trait ChatPort: Send + Sync + 'static {
    fn generate(&self, request: GenerateRequest) -> Box<dyn GenerateStream>;
}
