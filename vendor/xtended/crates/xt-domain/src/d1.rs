//! Decisions port (spec S2a §3.1): `POST /decisions/v1/systemone` of the tacInference d1 model.
//! The field names of `choice` follow the tacdb Go client; the others are confirmed by plan 03
//! against `third_party/tacinference/decisions-v1-2026-11.json`.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::chat::ProviderError;
use crate::ports::BoxFut;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct D1Request {
    /// "d1-2b".
    pub model: String,
    pub state: String,
    /// base64 or data URL; ≤ 8, ≤ 10 MB each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
    /// ≥ 1.
    pub questions: BTreeMap<String, D1Question>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum D1Question {
    Noul {
        instructions: String,
    },
    Choice {
        instructions: String,
        criteria: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        multiple: bool,
    },
    /// 2..=10 levels.
    Score {
        instructions: String,
        levels: BTreeMap<String, String>,
    },
    Number {
        instructions: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        range: Option<[f64; 2]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<f64>,
    },
    Text {
        instructions: String,
    },
    Date {
        instructions: String,
    },
    /// `max` 1..=64, default 16.
    Spans {
        instructions: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<u8>,
    },
    #[serde(rename = "box")]
    BoundingBox {
        instructions: String,
    },
    Boxes {
        instructions: String,
    },
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum D1Answer {
    Noul {
        probability: f64,
    },
    /// `choices`: every option picked when the question has `multiple: true`.
    Choice {
        choice: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        choices: Vec<String>,
        probabilities: BTreeMap<String, Option<f64>>,
        confidence: Option<f64>,
    },
    Score {
        score: String,
        probabilities: BTreeMap<String, f64>,
        confidence: Option<f64>,
        label: Option<String>,
    },
    Number {
        value: Option<f64>,
        found: bool,
    },
    Text {
        value: Option<String>,
        source: Option<String>,
        found: bool,
    },
    Date {
        value: Option<String>,
        source: Option<String>,
        found: bool,
    },
    Spans {
        spans: Vec<D1Span>,
    },
    #[serde(rename = "box")]
    BoundingBox(D1Box),
    Boxes {
        boxes: Vec<D1Box>,
    },
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct D1Span {
    pub text: String,
    pub start: u32,
    pub end: u32,
}

/// Fractions of the image.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct D1Box {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct D1Usage {
    pub input_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct D1Reply {
    pub model: String,
    pub answers: BTreeMap<String, D1Answer>,
    pub usage: D1Usage,
    pub latency_ms: u64,
}

pub trait DecisionsPort: Send + Sync + 'static {
    fn decide(
        &self,
        request: D1Request,
        deadline: Duration,
    ) -> BoxFut<'static, Result<D1Reply, ProviderError>>;
}
