use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use futures_util::future::join_all;
use serde_json::Value;
use tokio::time::timeout;

use crate::responses::tool_call::ToolCall;
use crate::tools::Tool;

pub(crate) struct ToolExecutor<'a> {
    workspace: PathBuf,
    tools: &'a [&'a dyn Tool],
}

impl<'a> ToolExecutor<'a> {
    pub(crate) fn new(workspace: &Path, tools: &'a [&'a dyn Tool]) -> Self {
        Self {
            workspace: workspace.to_owned(),
            tools,
        }
    }

    pub(crate) fn definitions(&self) -> Vec<Value> {
        self.tools.iter().map(|tool| tool.definition()).collect()
    }

    pub(crate) async fn execute<F>(
        &self,
        calls: &[ToolCall],
        tool_timeout: Duration,
        on_complete: F,
    ) -> Vec<String>
    where
        F: Fn(&ToolCall, &str) + Clone + Send + Sync,
    {
        join_all(calls.iter().map(|call| {
            let on_complete = on_complete.clone();
            async move {
                let output = match timeout(tool_timeout, async {
                    let tool = self
                        .tools
                        .iter()
                        .find(|tool| tool.name() == call.name)
                        .with_context(|| format!("unknown tool {:?}", call.name))?;
                    tool.execute(&self.workspace, &call.arguments).await
                })
                .await
                {
                    Ok(Ok(output)) => output,
                    Ok(Err(error)) => format!("Tool error: {error:#}"),
                    Err(_) => {
                        "Tool timed out. Changes made before interruption may remain.".to_owned()
                    }
                };
                on_complete(call, &output);
                output
            }
        }))
        .await
    }
}
