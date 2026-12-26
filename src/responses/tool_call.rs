use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
pub(crate) struct ToolCall {
    pub call_id: String,
    pub name: String,
    pub arguments: String,
}

impl ToolCall {
    pub(crate) const TYPE: &str = "function_call";

    pub(crate) fn output(self, output: String) -> ToolCallOutput {
        ToolCallOutput {
            call_id: self.call_id,
            output,
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename = "function_call_output")]
pub(crate) struct ToolCallOutput {
    pub call_id: String,
    pub output: String,
}

impl ToolCallOutput {
    pub(crate) const TYPE: &str = "function_call_output";
}
