//! Model profiles, routes, credential references, capabilities and provenance (spec S2a §4).

use std::collections::BTreeMap;
use std::fmt;

use crate::error::DomainError;
use crate::ports::PinnedItem;

pub const MODEL_META_SCHEMA_VERSION: u32 = 1;
pub const TACINFERENCE_CHAT_KEY: &str = "tacinference-chat";
pub const TACINFERENCE_D1_KEY: &str = "tacinference-d1";
pub const RESERVED_MODEL_KEYS: [&str; 2] = [TACINFERENCE_CHAT_KEY, TACINFERENCE_D1_KEY];
pub const TACINFERENCE_CHAT_MODEL: &str = "lfm3-1.7b";
pub const TACINFERENCE_D1_MODEL: &str = "d1-2b";
/// Credential reference used only by the synthesized profiles; refused in any stored meta.
pub const TACINFERENCE_CREDENTIAL: &str = "tacinference";
/// The only place in src/ that spells the name (static scan, index §2.3).
pub const FORBIDDEN_ENV_NAMES: [&str; 1] = ["LIQUID_API_KEY"];
pub const FORBIDDEN_ENV_PREFIX: &str = "TACINFERENCE_";
pub const DEFAULT_CONTEXT_TOKENS: u64 = 8192;

/// Longest endpoint or tacInference URL accepted, in bytes.
pub const MAX_URL_BYTES: usize = 2048;
/// Longest `<service>` or `<account>` of a `keyring:` reference, and longest env name, in bytes.
pub const MAX_CREDENTIAL_PART_BYTES: usize = 128;

fn invalid_model(reason: impl Into<String>) -> DomainError {
    DomainError::InvalidMeta {
        kind: "model".to_owned(),
        reason: reason.into(),
    }
}

/// Reads a field that serde would otherwise echo in its error ("unknown variant `…`", "invalid
/// type: integer `…`"): the value is read as JSON and refused with `message`, never with the value,
/// because a secret pasted in the wrong field must not reach a log or an API error.
fn deserialize_text<'de, D, T>(
    deserializer: D,
    message: &'static str,
    parse: impl FnOnce(&str) -> Option<T>,
) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
    value
        .as_str()
        .and_then(parse)
        .ok_or_else(|| serde::de::Error::custom(message))
}

/// A field that may be absent but, when present, is not null: an explicit null would be read as
/// absent and silently dropped on the next write.
fn not_null<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    match <Option<T> as serde::Deserialize>::deserialize(deserializer)? {
        Some(value) => Ok(Some(value)),
        None => Err(serde::de::Error::custom(
            "null is not allowed here (omit the field instead)",
        )),
    }
}

pub fn is_reserved_model_key(key: &str) -> bool {
    RESERVED_MODEL_KEYS.contains(&key)
}

/// In FORBIDDEN_ENV_NAMES or starting with FORBIDDEN_ENV_PREFIX. Used by the meta schema and by
/// every process builder's allowlist check.
pub fn is_forbidden_env(name: &str) -> bool {
    FORBIDDEN_ENV_NAMES.contains(&name) || name.starts_with(FORBIDDEN_ENV_PREFIX)
}

/// Serde as `as_str`; the deserializer never echoes a refused value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Adapter {
    OpenaiChat,
    Decisions,
}

impl Adapter {
    pub fn as_str(self) -> &'static str {
        match self {
            Adapter::OpenaiChat => "openai-chat",
            Adapter::Decisions => "decisions",
        }
    }

    pub fn parse(s: &str) -> Result<Adapter, DomainError> {
        [Adapter::OpenaiChat, Adapter::Decisions]
            .into_iter()
            .find(|adapter| adapter.as_str() == s)
            .ok_or_else(|| invalid_model("unknown adapter (openai-chat or decisions)"))
    }
}

impl<'de> serde::Deserialize<'de> for Adapter {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_text(
            deserializer,
            "unknown adapter (openai-chat or decisions)",
            |s| Adapter::parse(s).ok(),
        )
    }
}

/// Serde as `as_str`; the deserializer never echoes a refused value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Privacy {
    LocalOnly,
    RemoteAllowed,
}

impl Privacy {
    pub fn as_str(self) -> &'static str {
        match self {
            Privacy::LocalOnly => "local_only",
            Privacy::RemoteAllowed => "remote_allowed",
        }
    }

    pub fn parse(s: &str) -> Result<Privacy, DomainError> {
        [Privacy::LocalOnly, Privacy::RemoteAllowed]
            .into_iter()
            .find(|privacy| privacy.as_str() == s)
            .ok_or_else(|| invalid_model("unknown privacy (local_only or remote_allowed)"))
    }
}

impl<'de> serde::Deserialize<'de> for Privacy {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_text(
            deserializer,
            "unknown privacy (local_only or remote_allowed)",
            |s| Privacy::parse(s).ok(),
        )
    }
}

/// "env:<VAR>" (VAR = [A-Z_][A-Z0-9_]*), "keyring:<service>/<account>" (split at the first '/', both
/// non-empty, no control chars, ≤ 128 bytes each) or "tacinference". Serde as that string; the
/// deserializer never echoes a refused value.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(into = "String")]
pub enum CredentialRef {
    Env { var: String },
    Keyring { service: String, account: String },
    TacInference,
}

fn is_env_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_CREDENTIAL_PART_BYTES
        && (bytes[0].is_ascii_uppercase() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

fn is_keyring_part(part: &str) -> bool {
    !part.is_empty()
        && part.len() <= MAX_CREDENTIAL_PART_BYTES
        && !part.chars().any(char::is_control)
}

impl CredentialRef {
    /// Grammar only.
    pub fn parse(s: &str) -> Result<CredentialRef, DomainError> {
        // Never echo the text: a value pasted by mistake must not reach a log or an API error.
        let scheme = ["env:", "keyring:"]
            .into_iter()
            .find(|scheme| s.starts_with(scheme))
            .unwrap_or("unknown scheme");
        let malformed = || {
            invalid_model(format!(
                "malformed credential reference ({scheme}, {} bytes)",
                s.len()
            ))
        };
        if s == TACINFERENCE_CREDENTIAL {
            return Ok(CredentialRef::TacInference);
        }
        if let Some(var) = s.strip_prefix("env:") {
            return if is_env_name(var) {
                Ok(CredentialRef::Env {
                    var: var.to_owned(),
                })
            } else {
                Err(malformed())
            };
        }
        if let Some(rest) = s.strip_prefix("keyring:") {
            let (service, account) = rest.split_once('/').ok_or_else(malformed)?;
            return if is_keyring_part(service) && is_keyring_part(account) {
                Ok(CredentialRef::Keyring {
                    service: service.to_owned(),
                    account: account.to_owned(),
                })
            } else {
                Err(malformed())
            };
        }
        Err(malformed())
    }

    /// Rules of a stored meta (spec §4.1, §6.5): refuses TacInference and env names where is_forbidden_env.
    pub fn check_stored(&self) -> Result<(), DomainError> {
        match self {
            CredentialRef::TacInference => Err(invalid_model(
                "credential \"tacinference\" is reserved for the synthesized profiles",
            )),
            CredentialRef::Env { var } if is_forbidden_env(var) => {
                Err(invalid_model(format!("credential env:{var} is forbidden")))
            }
            _ => Ok(()),
        }
    }
}

/// The reference text, never a value.
impl fmt::Display for CredentialRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CredentialRef::Env { var } => write!(f, "env:{var}"),
            CredentialRef::Keyring { service, account } => write!(f, "keyring:{service}/{account}"),
            CredentialRef::TacInference => f.write_str(TACINFERENCE_CREDENTIAL),
        }
    }
}

impl<'de> serde::Deserialize<'de> for CredentialRef {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
        let Some(text) = value.as_str() else {
            return Err(serde::de::Error::custom(
                "credential must be a string reference",
            ));
        };
        // Only the reason: the meta error that wraps this one already says "invalid meta for model".
        CredentialRef::parse(text).map_err(|error| match error {
            DomainError::InvalidMeta { reason, .. } => serde::de::Error::custom(reason),
            other => serde::de::Error::custom(other),
        })
    }
}

impl From<CredentialRef> for String {
    fn from(value: CredentialRef) -> Self {
        value.to_string()
    }
}

/// Forms of the text that `parse_http_url` accepts besides refusing the bad parts.
#[derive(Clone, Copy)]
enum UrlForm {
    /// Exactly the WHATWG serialization of `url` (endpoints, stored as given).
    Canonical,
    /// An origin (path "/"): the serialization, the same without the final '/', or
    /// "scheme://host:port" with the port spelled out (the output of `validate_tacinference_url`).
    Origin,
}

/// The text has no control characters or whitespace, fits MAX_URL_BYTES and parses as an
/// absolute http(s) URL without userinfo (not even an empty one), query or fragment, written in
/// the `form` asked. The messages never echo the text, which may carry a credential in its userinfo.
fn parse_http_url(text: &str, what: &str, form: UrlForm) -> Result<url::Url, String> {
    if text.is_empty() || text.len() > MAX_URL_BYTES {
        return Err(format!("{what} must be 1..={MAX_URL_BYTES} bytes"));
    }
    // url::Url::parse trims and drops some of these silently; refuse them instead.
    if text.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!("{what} has whitespace or control characters"));
    }
    let url = url::Url::parse(text).map_err(|e| format!("{what} is not an absolute URL: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("{what} must be http or https"));
    }
    // `url` reports "http://@host/" as an empty username: look for the '@' in the authority. The
    // canonical-form check below also catches the spellings this split misses ("http:@host/",
    // "http:///@host/", "http:\\@host/"), which `url` rewrites as "http://host/".
    let authority = text.split_once("://").map_or("", |(_, rest)| {
        rest.split(['/', '?', '#']).next().unwrap_or("")
    });
    if authority.contains('@') || !url.username().is_empty() || url.password().is_some() {
        return Err(format!("{what} must not carry userinfo"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(format!("{what} must not carry a query or a fragment"));
    }
    if url.host().is_none() {
        return Err(format!("{what} has no host"));
    }
    // Non-canonical spellings ("127.1", "%6cocalhost", "HTTP:", default ports) would be stored as
    // written and compared byte by byte elsewhere: refuse them instead of normalizing silently.
    let serialized = url.as_str();
    let canonical = match form {
        UrlForm::Canonical => serialized == text,
        UrlForm::Origin => {
            let spelled_port = match (url.host_str(), url.port_or_known_default()) {
                (Some(host), Some(port)) => format!("{}://{host}:{port}", url.scheme()),
                _ => String::new(),
            };
            serialized == text
                || serialized.strip_suffix('/') == Some(text)
                || (url.path() == "/" && text.strip_suffix('/').unwrap_or(text) == spelled_port)
        }
    };
    if !canonical {
        // Safe to show: userinfo, query and fragment were refused above, so the serialization
        // carries none of them.
        return Err(format!(
            "{what} is not in canonical form; write it as {}",
            url.as_str()
        ));
    }
    Ok(url)
}

/// 127.0.0.0/8, [::1] or "localhost" (never resolved).
fn is_loopback_host(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip == std::net::Ipv6Addr::LOCALHOST,
        Some(url::Host::Domain(domain)) => domain == "localhost",
        None => false,
    }
}

/// Endpoint rule of spec §4.1: absolute http(s) URL without userinfo, query or fragment; LocalOnly needs a
/// loopback literal (127.0.0.0/8, [::1]) or "localhost"; RemoteAllowed needs https, or http on loopback.
pub fn validate_endpoint(endpoint: &str, privacy: Privacy) -> Result<(), DomainError> {
    let url = parse_http_url(endpoint, "endpoint", UrlForm::Canonical).map_err(invalid_model)?;
    let loopback = is_loopback_host(&url);
    match privacy {
        Privacy::LocalOnly if !loopback => Err(invalid_model(
            "local_only needs a loopback endpoint (127.0.0.0/8, [::1] or localhost)",
        )),
        Privacy::RemoteAllowed if url.scheme() != "https" && !loopback => Err(invalid_model(
            "remote_allowed needs https, or http on loopback",
        )),
        _ => Ok(()),
    }
}

/// tacInference URL (spec §6.6): http(s), loopback literal or "localhost", no userinfo/query/fragment,
/// path empty or "/". Returns the normalized "scheme://host:port".
pub fn validate_tacinference_url(url: &str) -> Result<String, DomainError> {
    let invalid = |reason: String| DomainError::InvalidMeta {
        kind: "tacinference.url".to_owned(),
        reason,
    };
    let parsed = parse_http_url(url, "tacinference url", UrlForm::Origin).map_err(invalid)?;
    if !is_loopback_host(&parsed) {
        return Err(invalid(
            "tacinference url must be on loopback (127.0.0.0/8, [::1] or localhost)".to_owned(),
        ));
    }
    if parsed.path() != "/" {
        return Err(invalid("tacinference url must not have a path".to_owned()));
    }
    let (Some(host), Some(port)) = (parsed.host_str(), parsed.port_or_known_default()) else {
        return Err(invalid("tacinference url has no host or port".to_owned()));
    };
    Ok(format!("{}://{host}:{port}", parsed.scheme()))
}

/// Glob of training.meta.model_selector: '*' matches any sequence; None matches every key (spec §5.2).
pub fn selector_matches(selector: Option<&str>, profile_key: &str) -> bool {
    let Some(pattern) = selector else {
        return true;
    };
    let (p, k) = (pattern.as_bytes(), profile_key.as_bytes());
    let (mut pi, mut ki) = (0usize, 0usize);
    // Position of the last '*' seen and the key position it is trying to absorb up to.
    let mut star: Option<(usize, usize)> = None;
    while ki < k.len() {
        if pi < p.len() && p[pi] == b'*' {
            star = Some((pi, ki));
            pi += 1;
        } else if pi < p.len() && p[pi] == k[ki] {
            pi += 1;
            ki += 1;
        } else if let Some((star_p, star_k)) = star {
            pi = star_p + 1;
            ki = star_k + 1;
            star = Some((star_p, star_k + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|b| *b == b'*')
}

// ---------------------------------------------------------------------------
// Capabilities, tuning, model and route metas, effective profile and provenance (plan 01, Task 2)

/// Longest `model_id`, in bytes.
pub const MAX_MODEL_ID_BYTES: usize = 256;

/// Meta fields that only a full definition may carry: their presence (even `null`) is refused
/// in the meta of a reserved key (spec §4.5).
const DESTINATION_FIELDS: [&str; 5] = ["adapter", "endpoint", "model_id", "privacy", "credential"];

fn invalid_route(reason: impl Into<String>) -> DomainError {
    DomainError::InvalidMeta {
        kind: "route".to_owned(),
        reason: reason.into(),
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityName {
    Stream,
    NativeTools,
    ParallelTools,
    StructuredOutput,
    JsonSchema,
    ImageInput,
    ContextTokens,
    MaxOutputTokens,
}

impl CapabilityName {
    pub const ALL: [CapabilityName; 8] = [
        CapabilityName::Stream,
        CapabilityName::NativeTools,
        CapabilityName::ParallelTools,
        CapabilityName::StructuredOutput,
        CapabilityName::JsonSchema,
        CapabilityName::ImageInput,
        CapabilityName::ContextTokens,
        CapabilityName::MaxOutputTokens,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            CapabilityName::Stream => "stream",
            CapabilityName::NativeTools => "native_tools",
            CapabilityName::ParallelTools => "parallel_tools",
            CapabilityName::StructuredOutput => "structured_output",
            CapabilityName::JsonSchema => "json_schema",
            CapabilityName::ImageInput => "image_input",
            CapabilityName::ContextTokens => "context_tokens",
            CapabilityName::MaxOutputTokens => "max_output_tokens",
        }
    }

    pub fn parse(s: &str) -> Result<CapabilityName, DomainError> {
        CapabilityName::ALL
            .into_iter()
            .find(|name| name.as_str() == s)
            .ok_or_else(|| invalid_model(format!("unknown capability {s:?}")))
    }

    /// ContextTokens | MaxOutputTokens.
    pub fn is_token_limit(self) -> bool {
        matches!(
            self,
            CapabilityName::ContextTokens | CapabilityName::MaxOutputTokens
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    Supported,
    Unsupported,
    Unknown,
}

/// Token limits take Tokens or Support(Unknown); every other name takes Support.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum CapabilityValue {
    Support(Support),
    Tokens(u64),
}

impl CapabilityValue {
    /// The value has the type `name` takes (a positive count for the token limits).
    fn fits(self, name: CapabilityName) -> bool {
        match (name.is_token_limit(), self) {
            (true, CapabilityValue::Tokens(n)) => n > 0,
            (true, CapabilityValue::Support(support)) => support == Support::Unknown,
            (false, CapabilityValue::Support(_)) => true,
            (false, CapabilityValue::Tokens(_)) => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilitySource {
    Admin,
    Adapter,
    Provider,
    Probe,
    Default,
}

impl CapabilitySource {
    /// Admin | Probe | Default (spec §4.1): the only sources a stored meta may carry.
    pub fn storable(self) -> bool {
        matches!(
            self,
            CapabilitySource::Admin | CapabilitySource::Probe | CapabilitySource::Default
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capability {
    pub value: CapabilityValue,
    pub source: CapabilitySource,
    /// RFC 3339 UTC "YYYY-MM-DDTHH:MM:SSZ".
    #[serde(
        default,
        deserialize_with = "not_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub checked_at: Option<String>,
}

pub type CapabilityMap = BTreeMap<CapabilityName, Capability>;

/// "YYYY-MM-DDTHH:MM:SSZ" with a real date and time: month 1..=12, day within the month (leap
/// years included), hour 0..=23, minute and second 0..=59.
fn is_rfc3339_utc(text: &str) -> bool {
    let bytes = text.as_bytes();
    let shape = bytes.len() == 20
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            10 => *byte == b'T',
            13 | 16 => *byte == b':',
            19 => *byte == b'Z',
            _ => byte.is_ascii_digit(),
        });
    if !shape {
        return false;
    }
    let number = |range: std::ops::Range<usize>| -> u32 {
        text[range].parse().expect("digits checked above")
    };
    let (year, month, day) = (number(0..4), number(5..7), number(8..10));
    let (hour, minute, second) = (number(11..13), number(14..16), number(17..19));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day) && hour <= 23 && minute <= 59 && second <= 59
}

fn check_capabilities(capabilities: &CapabilityMap) -> Result<(), DomainError> {
    for (name, capability) in capabilities {
        if !capability.value.fits(*name) {
            return Err(invalid_model(format!(
                "capability {}: value of the wrong type",
                name.as_str()
            )));
        }
        if !capability.source.storable() {
            return Err(invalid_model(format!(
                "capability {}: source must be admin, probe or default",
                name.as_str()
            )));
        }
        if let Some(checked_at) = &capability.checked_at
            && !is_rfc3339_utc(checked_at)
        {
            return Err(invalid_model(format!(
                "capability {}: checked_at is not YYYY-MM-DDTHH:MM:SSZ",
                name.as_str()
            )));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TuningMeta {
    /// 1..=64
    #[serde(
        default,
        deserialize_with = "not_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub tool_batch: Option<u32>,
    /// 0.0..=0.9
    #[serde(
        default,
        deserialize_with = "not_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub context_headroom_ratio: Option<f64>,
    /// 1..=600
    #[serde(
        default,
        deserialize_with = "not_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub step_deadline_s: Option<u64>,
}

impl TuningMeta {
    pub fn is_empty(&self) -> bool {
        self.tool_batch.is_none()
            && self.context_headroom_ratio.is_none()
            && self.step_deadline_s.is_none()
    }

    /// The tuning with the defaults of spec §4.1 for the absent fields.
    pub fn resolve(&self) -> Tuning {
        let default = Tuning::default();
        Tuning {
            tool_batch: self.tool_batch.unwrap_or(default.tool_batch),
            context_headroom_ratio: self
                .context_headroom_ratio
                .unwrap_or(default.context_headroom_ratio),
            step_deadline_s: self.step_deadline_s.unwrap_or(default.step_deadline_s),
        }
    }

    fn check(&self) -> Result<(), DomainError> {
        if self.tool_batch.is_some_and(|n| !(1..=64).contains(&n)) {
            return Err(invalid_model("tuning.tool_batch must be 1..=64"));
        }
        if self
            .context_headroom_ratio
            .is_some_and(|r| !(0.0..=0.9).contains(&r))
        {
            return Err(invalid_model(
                "tuning.context_headroom_ratio must be 0.0..=0.9",
            ));
        }
        if self
            .step_deadline_s
            .is_some_and(|s| !(1..=600).contains(&s))
        {
            return Err(invalid_model("tuning.step_deadline_s must be 1..=600"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tuning {
    pub tool_batch: u32,
    pub context_headroom_ratio: f64,
    pub step_deadline_s: u64,
}

/// 1, 0.2, 120 (spec §4.1).
impl Default for Tuning {
    fn default() -> Self {
        Tuning {
            tool_batch: 1,
            context_headroom_ratio: 0.2,
            step_deadline_s: 120,
        }
    }
}

/// Meta of model/<key> (spec §4.1). Full definition: adapter, endpoint, model_id and privacy required.
/// Reserved keys: only schema_version, capabilities and tuning; the presence of adapter, endpoint,
/// model_id, privacy or credential (even null) is refused. An absent capability means unknown/default.
/// An absent credential means null; the canonical form omits it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelMeta {
    /// Must be 1.
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<Adapter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privacy: Option<Privacy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<CredentialRef>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub capabilities: CapabilityMap,
    #[serde(default, skip_serializing_if = "TuningMeta::is_empty")]
    pub tuning: TuningMeta,
}

/// The two shapes a model meta may take (spec §4.1, §4.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// adapter, endpoint, model_id and privacy present; credential optional.
    Full,
    /// none of the destination fields present, not even as null.
    Reserved,
}

impl ModelMeta {
    /// Schema checks that do not depend on the key: JSON shape, schema_version, capabilities,
    /// tuning, credential and the endpoint of a full definition. Returns the meta and its shape.
    fn parse_any(meta: &serde_json::Value) -> Result<(ModelMeta, Shape), DomainError> {
        let Some(object) = meta.as_object() else {
            return Err(invalid_model("meta must be a JSON object"));
        };
        let parsed: ModelMeta =
            serde_json::from_value(meta.clone()).map_err(|e| invalid_model(e.to_string()))?;
        if parsed.schema_version != MODEL_META_SCHEMA_VERSION {
            return Err(invalid_model(format!(
                "schema_version must be {MODEL_META_SCHEMA_VERSION}"
            )));
        }
        parsed.check_content()?;
        if let Some(credential) = &parsed.credential {
            credential.check_stored()?;
        }
        let shape = if DESTINATION_FIELDS
            .iter()
            .all(|field| !object.contains_key(*field))
        {
            Shape::Reserved
        } else {
            parsed.check_full()?;
            Shape::Full
        };
        Ok((parsed, shape))
    }

    fn check_full(&self) -> Result<(), DomainError> {
        let (Some(_), Some(endpoint), Some(model_id), Some(privacy)) =
            (self.adapter, &self.endpoint, &self.model_id, self.privacy)
        else {
            return Err(invalid_model(
                "adapter, endpoint, model_id and privacy are required",
            ));
        };
        if model_id.is_empty()
            || model_id.len() > MAX_MODEL_ID_BYTES
            || model_id.chars().any(char::is_control)
        {
            return Err(invalid_model(format!(
                "model_id must be 1..={MAX_MODEL_ID_BYTES} bytes without control characters"
            )));
        }
        validate_endpoint(endpoint, privacy)
    }

    /// Key-independent check: the union of the full and the reserved-key shapes.
    pub(crate) fn validate_any(meta: &serde_json::Value) -> Result<(), DomainError> {
        Self::parse_any(meta).map(|_| ())
    }

    /// Full validation of spec §4.1/§4.5 for this key (what validate_item_meta runs for Kind::Model).
    pub fn from_value(key: &str, meta: &serde_json::Value) -> Result<ModelMeta, DomainError> {
        let (parsed, shape) = Self::parse_any(meta)?;
        match (is_reserved_model_key(key), shape) {
            (true, Shape::Reserved) | (false, Shape::Full) => Ok(parsed),
            (true, Shape::Full) => Err(invalid_model(format!(
                "model/{key} is reserved: only schema_version, capabilities and tuning are allowed"
            ))),
            (false, Shape::Reserved) => Err(invalid_model(
                "adapter, endpoint, model_id and privacy are required",
            )),
        }
    }

    pub fn to_value(&self) -> serde_json::Value {
        serde_json::to_value(self).expect("ModelMeta always serializes")
    }

    /// adapter, endpoint, model_id and privacy all equal (import rule of spec §4.6).
    pub fn same_destination(&self, other: &ModelMeta) -> bool {
        self.adapter == other.adapter
            && self.endpoint == other.endpoint
            && self.model_id == other.model_id
            && self.privacy == other.privacy
    }

    /// `agent model add --capability/--tuning` (spec §4.2): passed fields get source Admin, checked_at None.
    /// Refuses a result whose capabilities or tuning a stored meta could not carry.
    pub fn merge_admin(
        &self,
        capabilities: &BTreeMap<CapabilityName, CapabilityValue>,
        tuning: &TuningMeta,
    ) -> Result<ModelMeta, DomainError> {
        let mut out = self.clone();
        for (name, value) in capabilities {
            out.capabilities.insert(
                *name,
                Capability {
                    value: *value,
                    source: CapabilitySource::Admin,
                    checked_at: None,
                },
            );
        }
        if tuning.tool_batch.is_some() {
            out.tuning.tool_batch = tuning.tool_batch;
        }
        if tuning.context_headroom_ratio.is_some() {
            out.tuning.context_headroom_ratio = tuning.context_headroom_ratio;
        }
        if tuning.step_deadline_s.is_some() {
            out.tuning.step_deadline_s = tuning.step_deadline_s;
        }
        out.check_content()?;
        Ok(out)
    }

    /// `agent model add --adapter …` over an active revision: `new`, without the Probe capabilities of
    /// `self` when the destination (adapter, endpoint or model_id) changed. When it did not change,
    /// the Probe capabilities of `self` that `new` does not set are kept.
    pub fn replace_with(&self, new: ModelMeta) -> ModelMeta {
        let mut out = new;
        let same = self.adapter == out.adapter
            && self.endpoint == out.endpoint
            && self.model_id == out.model_id;
        if same {
            for (name, capability) in &self.capabilities {
                if capability.source == CapabilitySource::Probe {
                    out.capabilities
                        .entry(*name)
                        .or_insert_with(|| capability.clone());
                }
            }
        }
        out
    }

    /// `reset-profile`: Probe entries removed (back to unknown).
    pub fn reset_probe(&self) -> ModelMeta {
        let mut out = self.clone();
        out.capabilities
            .retain(|_, capability| capability.source != CapabilitySource::Probe);
        out
    }

    /// Probe result: fills only capabilities that are absent or Unknown with source Default/Probe;
    /// each filled one gets source Probe and `checked_at`. Refuses a value of the wrong type or a
    /// malformed `checked_at` instead of storing it.
    pub fn apply_probe(
        &self,
        found: &BTreeMap<CapabilityName, CapabilityValue>,
        checked_at: &str,
    ) -> Result<ModelMeta, DomainError> {
        let mut out = self.clone();
        for (name, value) in found {
            let fillable = match out.capabilities.get(name) {
                None => true,
                Some(current) => {
                    current.value == CapabilityValue::Support(Support::Unknown)
                        && matches!(
                            current.source,
                            CapabilitySource::Default | CapabilitySource::Probe
                        )
                }
            };
            if fillable {
                out.capabilities.insert(
                    *name,
                    Capability {
                        value: *value,
                        source: CapabilitySource::Probe,
                        checked_at: Some(checked_at.to_owned()),
                    },
                );
            }
        }
        out.check_content()?;
        Ok(out)
    }

    /// The capability and tuning rules of a stored meta (what `parse_any` checks after serde).
    fn check_content(&self) -> Result<(), DomainError> {
        check_capabilities(&self.capabilities)?;
        self.tuning.check()
    }

    pub fn with_credential(&self, credential: Option<CredentialRef>) -> ModelMeta {
        ModelMeta {
            credential,
            ..self.clone()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelProfile {
    pub key: String,
    pub revision: u64,
    pub sha256: String,
    pub meta: ModelMeta,
}

impl ModelProfile {
    pub fn from_pinned(item: &PinnedItem) -> Result<ModelProfile, DomainError> {
        Ok(ModelProfile {
            key: item.key.clone(),
            revision: item.revision,
            sha256: item.sha256.clone(),
            meta: ModelMeta::from_value(&item.key, &item.meta)?,
        })
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum TaskClass {
    Conversation,
    Planning,
    Classification,
    Summary,
    Verification,
}

impl TaskClass {
    pub const ALL: [TaskClass; 5] = [
        TaskClass::Conversation,
        TaskClass::Planning,
        TaskClass::Classification,
        TaskClass::Summary,
        TaskClass::Verification,
    ];
    /// The classes the S2a router uses; Summary and Verification are reserved names (spec §4.3).
    pub const USED: [TaskClass; 3] = [
        TaskClass::Conversation,
        TaskClass::Planning,
        TaskClass::Classification,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            TaskClass::Conversation => "conversation",
            TaskClass::Planning => "planning",
            TaskClass::Classification => "classification",
            TaskClass::Summary => "summary",
            TaskClass::Verification => "verification",
        }
    }

    pub fn parse(s: &str) -> Result<TaskClass, DomainError> {
        TaskClass::ALL
            .into_iter()
            .find(|class| class.as_str() == s)
            .ok_or_else(|| invalid_route(format!("unknown task class {s:?}")))
    }

    /// Classification → Decisions; the others → OpenaiChat.
    pub fn adapter(self) -> Adapter {
        match self {
            TaskClass::Classification => Adapter::Decisions,
            _ => Adapter::OpenaiChat,
        }
    }

    /// Classification → tacinference-d1; the others → tacinference-chat.
    pub fn local_key(self) -> &'static str {
        match self {
            TaskClass::Classification => TACINFERENCE_D1_KEY,
            _ => TACINFERENCE_CHAT_KEY,
        }
    }
}

/// Meta of route/<class>: {"model": "<key>" | null}; "model" is required, null allowed (spec §4.3).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteMeta {
    #[serde(deserialize_with = "crate::knowledge::required")]
    pub model: Option<String>,
}

impl RouteMeta {
    /// Schema check of a route meta; the target key is checked by `knowledge::references`.
    pub(crate) fn parse(meta: &serde_json::Value) -> Result<RouteMeta, DomainError> {
        if !meta.is_object() {
            return Err(invalid_route("meta must be a JSON object"));
        }
        serde_json::from_value(meta.clone()).map_err(|e| invalid_route(e.to_string()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRoute {
    pub class: TaskClass,
    pub revision: u64,
    pub model: Option<String>,
}

impl ModelRoute {
    /// The key is a TaskClass and the meta a valid RouteMeta whose target is a valid key.
    pub fn from_pinned(item: &PinnedItem) -> Result<ModelRoute, DomainError> {
        let class = TaskClass::parse(&item.key)?;
        let model = RouteMeta::parse(&item.meta)?.model;
        if let Some(target) = &model {
            crate::knowledge::validate_key(target)
                .map_err(|_| invalid_route(format!("model: invalid key {target}")))?;
        }
        Ok(ModelRoute {
            class,
            revision: item.revision,
            model,
        })
    }
}

/// Resolved profile (spec §4.2): every CapabilityName present, with the source that decided it.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectiveProfile {
    pub key: String,
    /// None for a synthesized profile without a model/<key> item.
    pub revision: Option<u64>,
    pub synthesized: bool,
    pub adapter: Adapter,
    pub endpoint: String,
    pub model_id: String,
    pub privacy: Privacy,
    pub credential: Option<CredentialRef>,
    pub capabilities: CapabilityMap,
    pub tuning: Tuning,
}

impl EffectiveProfile {
    /// Unknown when the capability is absent; Supported for a known token count.
    pub fn support(&self, name: CapabilityName) -> Support {
        match self.capabilities.get(&name).map(|c| c.value) {
            Some(CapabilityValue::Support(support)) => support,
            Some(CapabilityValue::Tokens(_)) => Support::Supported,
            None => Support::Unknown,
        }
    }

    pub fn tokens(&self, name: CapabilityName) -> Option<u64> {
        match self.capabilities.get(&name).map(|c| c.value) {
            Some(CapabilityValue::Tokens(n)) => Some(n),
            _ => None,
        }
    }

    /// DEFAULT_CONTEXT_TOKENS when unknown.
    pub fn context_tokens(&self) -> u64 {
        self.tokens(CapabilityName::ContextTokens)
            .unwrap_or(DEFAULT_CONTEXT_TOKENS)
    }

    /// Always carries the capabilities; the reducer clears a repetition (index §4.1.6).
    pub fn provenance(&self, package_revision: Option<String>) -> ModelProvenance {
        ModelProvenance {
            profile_key: self.key.clone(),
            profile_revision: self.revision,
            model_id: self.model_id.clone(),
            package_revision,
            capabilities: Some(self.capabilities.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModelProvenance {
    pub profile_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_revision: Option<u64>,
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_revision: Option<String>,
    /// None when equal to the previous step of the same turn (the reducer clears it, §4.1.6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<CapabilityMap>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IntentSuggestion {
    /// Option ("answer" | "inspect" | "propose" | "apply" | "clarify") → probability in parts per million.
    pub distribution: BTreeMap<String, u32>,
    pub profile_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_from: Option<String>,
}

impl IntentSuggestion {
    /// Highest; ties by option name (the first in name order wins).
    pub fn top(&self) -> Option<(&str, u32)> {
        let mut best: Option<(&str, u32)> = None;
        for (option, ppm) in &self.distribution {
            if best.is_none_or(|(_, top)| *ppm > top) {
                best = Some((option.as_str(), *ppm));
            }
        }
        best
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModelFallback {
    pub from: String,
    pub to: String,
    pub reason: String,
}
