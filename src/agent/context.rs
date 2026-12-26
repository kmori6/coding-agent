use serde_json::Value;
use std::collections::HashSet;

use crate::llms::{Request, Usage};
use crate::responses::compaction::Compaction;
use crate::responses::tool_call::{ToolCall, ToolCallOutput};

pub(crate) const DEFAULT_COMPACT_THRESHOLD: u64 = 200_000;

pub(crate) struct Context {
    input_start: usize,
    compact_threshold: Option<u64>,
}

impl Context {
    pub fn new(compact_threshold: Option<u64>) -> Self {
        Self {
            input_start: 0,
            compact_threshold,
        }
    }

    pub fn restore(&mut self, history: &[Value]) {
        self.input_start = 0;
        let mut pending_calls = HashSet::new();
        for (index, item) in history.iter().enumerate() {
            match item["type"].as_str() {
                Some(ToolCall::TYPE) => {
                    if let Some(call_id) = item["call_id"].as_str() {
                        pending_calls.insert(call_id);
                    }
                }
                Some(ToolCallOutput::TYPE) => {
                    if let Some(call_id) = item["call_id"].as_str() {
                        pending_calls.remove(call_id);
                    }
                }
                _ => {}
            }
            if Compaction::from_item(item).is_some() && pending_calls.is_empty() {
                self.input_start = index;
            }
        }
    }

    pub fn input<'a>(&self, history: &'a [Value]) -> &'a [Value] {
        &history[self.input_start..]
    }

    pub fn request<'a>(
        &self,
        history: &'a [Value],
        instructions: &'a str,
        tools: &'a [Value],
    ) -> Request<'a> {
        Request {
            instructions,
            input: self.input(history),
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
        let mut compacted = false;
        let mut pending_call = false;
        for (offset, item) in output.iter().enumerate() {
            // Every local call must still precede its output in the next request.
            if item["type"] == ToolCall::TYPE {
                pending_call = true;
            }
            if Compaction::from_item(item).is_some() {
                compacted = true;
                if !pending_call {
                    self.input_start = response_start + offset;
                }
            }
        }
        if compacted {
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
}
