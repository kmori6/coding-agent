use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::llms::Usage;
use crate::repositories::session::SessionRepository;
use crate::responses::tool_call::{ToolCall, ToolCallOutput};

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct SessionInfo {
    pub id: String,
    pub workspace: PathBuf,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Completed,
    Cancelled,
    Error,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Record {
    Input { item: Value },
    Response { items: Vec<Value> },
    ToolResult { item: Value },
    TurnFinished { outcome: Outcome, usage: Usage },
}

pub(crate) struct Session {
    id: String,
    history: Vec<Value>,
    repository: SessionRepository,
}

impl Session {
    pub(crate) fn new(info: SessionInfo, repository: SessionRepository) -> Result<Self> {
        let mut session = Self {
            id: info.id,
            history: Vec::new(),
            repository,
        };
        for record in session.repository.read()? {
            session.update_history(record);
        }
        Ok(session)
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn history(&self) -> &[Value] {
        &self.history
    }

    pub(crate) fn append_record(&mut self, record: Record) -> Result<()> {
        self.repository.append(&record)?;
        self.update_history(record);
        Ok(())
    }

    pub(crate) fn recover_interrupted_calls(&mut self) -> Result<()> {
        let mut pending = Vec::new();
        for item in &self.history {
            let Some(call_id) = item["call_id"].as_str() else {
                continue;
            };
            match item["type"].as_str() {
                Some(ToolCall::TYPE) => pending.push(call_id.to_owned()),
                Some(ToolCallOutput::TYPE) => pending.retain(|id| id != call_id),
                _ => {}
            }
        }

        for call_id in &pending {
            self.append_record(
                Record::ToolResult {
                    item: serde_json::to_value(ToolCallOutput {
                        call_id: call_id.clone(),
                        output: "Interrupted before a result was saved. The outcome is unknown. Do not repeat the operation automatically; verify the workspace and ask the user before retrying.".to_owned(),
                    })?,
                },
            )?;
        }
        Ok(())
    }

    fn update_history(&mut self, record: Record) {
        match record {
            Record::Input { item } | Record::ToolResult { item } => {
                self.history.push(item);
            }
            Record::Response { items } => {
                self.history.extend(items);
            }
            Record::TurnFinished { .. } => {}
        }
    }
}
