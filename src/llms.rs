mod openai;

use std::fmt;
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use self::openai::OpenAi;

pub(crate) const MAX_OUTPUT_TOKENS: u64 = 8192;
pub(crate) const MAX_WEB_CALLS: usize = 3;

pub(crate) trait Llm {
    async fn respond(
        &self,
        request: Request<'_>,
        on_event: impl FnMut(ResponseEvent) -> Result<()>,
    ) -> Result<Response>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TextPhase {
    Commentary,
    Answer,
}

#[derive(Debug)]
pub(crate) enum ResponseEvent {
    TextDelta {
        item_id: String,
        phase: TextPhase,
        text: String,
    },
    WebSearch {
        call_id: String,
        action: Option<WebSearchAction>,
        status: WebSearchStatus,
    },
}

#[derive(Debug)]
pub(crate) enum WebSearchAction {
    Search { query: String, other_queries: usize },
    OpenPage(Option<String>),
    FindInPage(Option<String>),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum WebSearchStatus {
    Running,
    Complete,
    Failed,
    Unconfirmed,
}

#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub instructions: &'a str,
    pub input: &'a [Value],
    pub tools: &'a [Value],
    pub compact_threshold: Option<u64>,
}

#[derive(Debug)]
pub(crate) struct Retryable {
    pub after: Option<Duration>,
    pub message: String,
}

impl fmt::Display for Retryable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Retryable {}

#[derive(Deserialize)]
pub struct Response {
    pub status: String,
    pub output: Vec<Value>,
    pub usage: Option<Usage>,
    pub incomplete_details: Option<IncompleteDetails>,
    pub error: Option<ResponseError>,
    tool_usage: Option<Value>,
    #[serde(skip)]
    pub estimated_cost_micros: Option<u64>,
}

#[derive(Deserialize)]
pub struct IncompleteDetails {
    pub reason: String,
}

#[derive(Deserialize)]
pub struct ResponseError {
    pub message: String,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub input_tokens_details: InputTokens,
    pub output_tokens: u64,
}

impl Usage {
    pub(crate) fn summary(&self) -> Option<String> {
        if self.input_tokens == 0 && self.output_tokens == 0 {
            return None;
        }

        Some(format!(
            "Tokens  {} input · {} cache read · {} cache write · {} output",
            format_tokens(self.input_tokens),
            format_tokens(self.input_tokens_details.cached_tokens),
            format_tokens(self.input_tokens_details.cache_write_tokens),
            format_tokens(self.output_tokens)
        ))
    }
}

fn format_tokens(tokens: u64) -> String {
    if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
pub struct InputTokens {
    pub cached_tokens: u64,
    #[serde(default)]
    pub(crate) cache_write_tokens: u64,
}

impl Response {
    pub fn web_search_calls(&self) -> usize {
        self.output
            .iter()
            .filter(|item| item["type"] == "web_search_call")
            .count()
    }

    pub fn reply_text(&self) -> String {
        self.output
            .iter()
            .filter(|item| item["type"] == "message")
            .filter(|item| item["phase"] != "commentary")
            .filter_map(|item| item["content"].as_array())
            .flatten()
            .filter_map(|part| match part["type"].as_str() {
                Some("output_text") => part["text"].as_str(),
                Some("refusal") => part["refusal"].as_str(),
                _ => None,
            })
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn source_urls(&self) -> impl Iterator<Item = &str> {
        self.output
            .iter()
            .filter(|item| item["type"] == "message")
            .filter(|item| item["phase"] != "commentary")
            .filter_map(|item| item["content"].as_array())
            .flatten()
            .filter_map(|part| part["annotations"].as_array())
            .flatten()
            .filter(|citation| citation["type"] == "url_citation")
            .filter_map(|citation| citation["url"].as_str())
            .filter(|url| {
                (url.starts_with("https://") || url.starts_with("http://"))
                    && !url.chars().any(|ch| ch.is_whitespace() || ch.is_control())
            })
    }
}

#[cfg(test)]
mod tests {
    use super::Response;
    use serde_json::json;

    #[test]
    fn reply_text_omits_intermediate_commentary() {
        let response: Response = serde_json::from_value(json!({
            "status": "completed",
            "output": [
                {
                    "type": "message",
                    "phase": "commentary",
                    "content": [{"type": "output_text", "text": "Inspecting the task."}]
                },
                {
                    "type": "message",
                    "phase": "final_answer",
                    "content": [{"type": "output_text", "text": "Done."}]
                }
            ]
        }))
        .unwrap();

        assert_eq!(response.reply_text(), "Done.");
    }

    #[test]
    fn usage_summary_shows_cache_read_and_write_as_input_details() {
        let usage = super::Usage {
            input_tokens: 24_800,
            input_tokens_details: super::InputTokens {
                cached_tokens: 18_200,
                cache_write_tokens: 1_200,
            },
            output_tokens: 312,
        };

        assert_eq!(
            usage.summary().as_deref(),
            Some("Tokens  24.8k input · 18.2k cache read · 1.2k cache write · 312 output")
        );
    }

    #[test]
    fn usage_summary_shows_zero_cache_details() {
        let usage = super::Usage {
            input_tokens: 120,
            input_tokens_details: super::InputTokens::default(),
            output_tokens: 8,
        };

        assert_eq!(
            usage.summary().as_deref(),
            Some("Tokens  120 input · 0 cache read · 0 cache write · 8 output")
        );
    }
}
