use serde_json::Value;
use std::collections::HashMap;

use crate::llms::{Request, Usage};
use crate::responses::compaction::Compaction;
use crate::responses::tool_call::{ToolCall, ToolCallOutput};

pub(crate) const DEFAULT_COMPACT_THRESHOLD: u64 = 200_000;

pub(crate) struct Context {
    input_start: usize,
    calls_before_compaction: Vec<usize>,
    compact_threshold: Option<u64>,
}

impl Context {
    pub fn new(compact_threshold: Option<u64>) -> Self {
        Self {
            input_start: 0,
            calls_before_compaction: Vec::new(),
            compact_threshold,
        }
    }

    pub fn restore(&mut self, history: &[Value]) {
        self.input_start = 0;
        self.calls_before_compaction.clear();
        self.advance_compaction(history, 0);
    }

    pub fn request<'a>(
        &self,
        history: &'a [Value],
        prefix: &'a [Value],
        tools: &'a [Value],
    ) -> Request<'a> {
        let retained_calls = self
            .calls_before_compaction
            .iter()
            .map(|&index| &history[index]);
        Request {
            input: prefix
                .iter()
                .chain(retained_calls)
                .chain(&history[self.input_start..])
                .collect(),
            tools,
            compact_threshold: self.compact_threshold,
        }
    }

    pub fn observe_response(
        &mut self,
        response_start: usize,
        output: &[Value],
        usage: Option<&Usage>,
    ) -> Option<String> {
        if self.advance_compaction(output, response_start) {
            return Some("Context compacted.".to_owned());
        }
        let threshold = self.compact_threshold?;
        let input_tokens = usage?.input_tokens;
        (input_tokens >= threshold - threshold / 10).then(|| {
            format!(
                "Context input usage: {input_tokens} tokens (compaction threshold: {threshold} rendered tokens)."
            )
        })
    }

    fn advance_compaction(&mut self, items: &[Value], start: usize) -> bool {
        let Some(boundary) = items
            .iter()
            .rposition(|item| Compaction::from_item(item).is_some())
        else {
            return false;
        };

        // Keep calls whose results had not been recorded at the new boundary.
        let mut pending_calls = HashMap::new();
        for (index, item) in items[..boundary].iter().enumerate() {
            let Some(call_id) = item["call_id"].as_str() else {
                continue;
            };
            match item["type"].as_str() {
                Some(ToolCall::TYPE) => {
                    pending_calls.insert(call_id, start + index);
                }
                Some(ToolCallOutput::TYPE) => {
                    pending_calls.remove(call_id);
                }
                _ => {}
            }
        }

        self.input_start = start + boundary;
        self.calls_before_compaction.clear();
        self.calls_before_compaction
            .extend(pending_calls.into_values());
        self.calls_before_compaction.sort_unstable();
        true
    }
}
