use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue, RETRY_AFTER};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Llm, MAX_OUTPUT_TOKENS, MAX_WEB_CALLS, Request, Response, ResponseEvent, Retryable, TextPhase,
    WebSearchAction, WebSearchStatus,
};

const RESPONSES_URL: &str = "https://api.openai.com/v1/responses";

pub struct OpenAi {
    http: reqwest::Client,
    model: String,
    reasoning_effort: String,
    estimate_cost: bool,
    web_search: bool,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum StreamEvent {
    #[serde(
        rename = "response.output_text.delta",
        alias = "response.refusal.delta"
    )]
    TextDelta {
        item_id: String,
        delta: String,
        output_index: usize,
        content_index: usize,
    },
    #[serde(rename = "response.completed")]
    Completed { response: Response },
    #[serde(rename = "response.failed", alias = "response.incomplete")]
    Stopped { response: Response },
    #[serde(rename = "response.output_item.added")]
    OutputItemAdded { item: Value },
    #[serde(rename = "response.output_item.done")]
    OutputItemDone { item: Value },
    #[serde(rename = "response.web_search_call.completed")]
    WebSearchCompleted { item_id: String },
    #[serde(rename = "error")]
    Error { message: String },
    #[serde(other)]
    Other,
}

impl OpenAi {
    pub fn new(
        key: &str,
        model: String,
        reasoning_effort: String,
        estimate_cost: bool,
        web_search: bool,
    ) -> Result<Self> {
        ensure!(
            !estimate_cost || model == "gpt-6-luna",
            "cost estimation is unavailable for {model:?}; set TASK_MAX_USD=0 to disable the dollar limit"
        );
        let mut authorization = HeaderValue::from_str(&format!("Bearer {}", key.trim()))
            .context("invalid OPENAI_API_KEY format")?;
        authorization.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, authorization);

        let http = reqwest::Client::builder()
            .default_headers(headers)
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(120))
            .build()
            .context("could not initialize the OpenAI client")?;
        Ok(Self {
            http,
            model,
            reasoning_effort,
            estimate_cost,
            web_search,
        })
    }

    fn finish_response(&self, mut response: Response) -> Response {
        if self.estimate_cost
            && let Some(usage) = &response.usage
        {
            // GPT-6 Luna Standard rates in billionths of a dollar per token.
            let (input_rate, read_rate, write_rate, output_rate) = if usage.input_tokens > 272_000 {
                (200, 20, 250, 750)
            } else {
                (100, 10, 125, 500)
            };
            let cache_reads = usage
                .input_tokens_details
                .cached_tokens
                .min(usage.input_tokens);
            let cache_writes = usage
                .input_tokens_details
                .cache_write_tokens
                .min(usage.input_tokens - cache_reads);
            let uncached = usage.input_tokens - cache_reads - cache_writes;
            let token_cost_nanos = uncached * input_rate
                + cache_reads * read_rate
                + cache_writes * write_rate
                + usage.output_tokens * output_rate;
            let searches = response.tool_usage.as_ref().map_or_else(
                || response.web_search_calls() as u64,
                |usage| usage["web_search"]["num_requests"].as_u64().unwrap_or(0),
            );
            // A billable web search costs $0.01 in addition to model tokens.
            response.estimated_cost_micros =
                Some(token_cost_nanos.div_ceil(1000) + searches * 10_000);
        }
        response
    }
}

impl Llm for OpenAi {
    async fn respond(
        &self,
        request: Request<'_>,
        mut on_event: impl FnMut(ResponseEvent) -> Result<()>,
    ) -> Result<Response> {
        let mut tools = request.tools.to_vec();
        if self.web_search {
            tools.push(json!({"type": "web_search"}));
        }
        let mut body = json!({
            "model": self.model,
            "instructions": request.instructions,
            "input": request.input,
            "tools": tools,
            "store": false,
            "stream": true,
            "parallel_tool_calls": true,
            "max_output_tokens": MAX_OUTPUT_TOKENS,
            "reasoning": {"effort": self.reasoning_effort},
            "service_tier": if self.estimate_cost { "default" } else { "auto" },
        });
        if self.web_search {
            body["max_tool_calls"] = json!(MAX_WEB_CALLS);
        }
        if let Some(threshold) = request.compact_threshold {
            body["context_management"] = json!([{
                "type": "compaction",
                "compact_threshold": threshold,
            }]);
        }
        let response = self
            .http
            .post(RESPONSES_URL)
            .header(ACCEPT, "text/event-stream")
            .json(&body)
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) if error.is_connect() && error.is_timeout() => {
                return Err(Retryable {
                    after: None,
                    message: format!("OpenAI connection timed out: {error}"),
                }
                .into());
            }
            Err(error) => return Err(error).context("OpenAI request failed"),
        };

        let status = response.status();
        if status == StatusCode::UNAUTHORIZED {
            bail!("OpenAI HTTP 401: OpenAI rejected the API key");
        }
        if !status.is_success() {
            let after = response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
                .map(Duration::from_secs);
            let body = response.json::<Value>().await.unwrap_or_default();
            let code = body["error"]["code"].as_str().unwrap_or("unknown_error");
            let kind = body["error"]["type"].as_str().unwrap_or("");
            let message = body["error"]["message"].as_str().unwrap_or("");
            let message = format!("OpenAI API error ({status}, {code}) {message}");
            if matches!(status.as_u16(), 500 | 502 | 503 | 504)
                || (status == StatusCode::TOO_MANY_REQUESTS
                    && (code == "rate_limit_exceeded" || kind == "rate_limit_error")
                    && code != "insufficient_quota")
            {
                return Err(Retryable { after, message }.into());
            }
            bail!(message);
        }

        let events = response.bytes_stream().eventsource();
        futures_util::pin_mut!(events);
        let mut text_part = None;
        let mut message_phases = HashMap::new();
        while let Some(event) = events.next().await {
            let event = event.context("could not read the OpenAI response stream")?;
            if event.data == "[DONE]" {
                break;
            }

            match serde_json::from_str(&event.data).context("invalid OpenAI stream event")? {
                StreamEvent::TextDelta {
                    item_id,
                    delta,
                    output_index,
                    content_index,
                } if !delta.is_empty() => {
                    let phase = message_phases
                        .get(&item_id)
                        .copied()
                        .unwrap_or(TextPhase::Answer);
                    let part = (item_id.clone(), output_index, content_index, phase);
                    if let Some((previous_id, _, _, previous_phase)) = &text_part
                        && text_part.as_ref().is_some_and(|last| last != &part)
                    {
                        on_event(ResponseEvent::TextDelta {
                            item_id: previous_id.clone(),
                            phase: *previous_phase,
                            text: "\n".to_owned(),
                        })?;
                    }
                    text_part = Some(part);
                    on_event(ResponseEvent::TextDelta {
                        item_id,
                        phase,
                        text: delta,
                    })?;
                }
                StreamEvent::Stopped { response } if response.status == "completed" => {
                    bail!("invalid OpenAI stream stop status");
                }
                StreamEvent::Completed { response } | StreamEvent::Stopped { response } => {
                    for item in &response.output {
                        if let Some(event) = web_search_event(item, Some(&response.status)) {
                            on_event(event)?;
                        }
                    }
                    return Ok(self.finish_response(response));
                }
                StreamEvent::OutputItemAdded { item } => match item["type"].as_str() {
                    Some("web_search_call") => {
                        if let Some(event) = web_search_event(&item, None) {
                            on_event(event)?;
                        }
                    }
                    Some("message") => {
                        if let Some(item_id) = item["id"].as_str() {
                            message_phases.insert(
                                item_id.to_owned(),
                                if item["phase"] == "commentary" {
                                    TextPhase::Commentary
                                } else {
                                    TextPhase::Answer
                                },
                            );
                        }
                    }
                    _ => {}
                },
                StreamEvent::OutputItemDone { item } => {
                    if let Some(event) = web_search_event(&item, None) {
                        on_event(event)?;
                    }
                }
                StreamEvent::WebSearchCompleted { item_id } => {
                    on_event(ResponseEvent::WebSearch {
                        call_id: item_id,
                        action: None,
                        status: WebSearchStatus::Complete,
                    })?;
                }
                StreamEvent::Error { message } => bail!("OpenAI stream error: {message}"),
                StreamEvent::TextDelta { .. } | StreamEvent::Other => {}
            }
        }

        bail!("OpenAI response stream ended before completion")
    }
}

fn web_search_event(item: &Value, response_status: Option<&str>) -> Option<ResponseEvent> {
    if item["type"] != "web_search_call" {
        return None;
    }
    let call_id = item["id"].as_str()?.to_owned();
    let status = match (item["status"].as_str(), response_status) {
        (Some("completed"), _) => WebSearchStatus::Complete,
        (Some("failed" | "incomplete"), _) => WebSearchStatus::Failed,
        (Some("in_progress" | "searching"), Some(_)) => WebSearchStatus::Unconfirmed,
        (_, None) => WebSearchStatus::Running,
        (_, Some("completed")) => WebSearchStatus::Complete,
        (_, Some(_)) => WebSearchStatus::Failed,
    };
    let action = &item["action"];
    let action = match action["type"].as_str() {
        Some("open_page") => Some(WebSearchAction::OpenPage(
            action["url"].as_str().map(str::to_owned),
        )),
        Some("find_in_page") => Some(WebSearchAction::FindInPage(
            action["url"].as_str().map(str::to_owned),
        )),
        _ => {
            let mut queries = action["queries"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|query| !query.trim().is_empty());
            queries
                .next()
                .or_else(|| {
                    action["query"]
                        .as_str()
                        .filter(|query| !query.trim().is_empty())
                })
                .map(|query| WebSearchAction::Search {
                    query: query.to_owned(),
                    other_queries: queries.count(),
                })
        }
    };
    Some(ResponseEvent::WebSearch {
        call_id,
        action,
        status,
    })
}

#[cfg(test)]
mod tests {
    use super::StreamEvent;
    use serde_json::json;

    #[test]
    fn recognizes_started_web_search_output_item() {
        let event: StreamEvent = serde_json::from_value(json!({
            "type": "response.output_item.added",
            "item": {
                "type": "web_search_call",
                "id": "ws_test"
            }
        }))
        .unwrap();
        assert!(matches!(
            event,
            StreamEvent::OutputItemAdded { item } if item["id"] == "ws_test"
        ));
    }

    #[test]
    fn decodes_commentary_message_and_text_delta_item_ids() {
        let item: StreamEvent = serde_json::from_value(json!({
            "type": "response.output_item.added",
            "item": {
                "type": "message",
                "id": "msg_commentary",
                "phase": "commentary"
            }
        }))
        .unwrap();
        let delta: StreamEvent = serde_json::from_value(json!({
            "type": "response.output_text.delta",
            "item_id": "msg_commentary",
            "output_index": 0,
            "content_index": 0,
            "delta": "Inspecting the task."
        }))
        .unwrap();

        assert!(matches!(
            item,
            StreamEvent::OutputItemAdded { item }
                if item["id"] == "msg_commentary" && item["phase"] == "commentary"
        ));
        assert!(matches!(
            delta,
            StreamEvent::TextDelta { item_id, delta, .. }
                if item_id == "msg_commentary" && delta == "Inspecting the task."
        ));
    }
}
