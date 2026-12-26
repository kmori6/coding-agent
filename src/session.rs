use std::fs::{self, DirBuilder, File};
use std::io::ErrorKind;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::Builder;

use crate::llms::Usage;
use crate::repositories::session::SessionRepository;
use crate::responses::tool_call::{ToolCall, ToolCallOutput};

const ID_LENGTH: usize = 16;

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
    Session { workspace: PathBuf },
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
    fn new(id: String, repository: SessionRepository) -> Self {
        Self {
            id,
            history: Vec::new(),
            repository,
        }
    }

    pub(crate) fn create(out_dir: &Path, workspace: &Path) -> Result<Self> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(out_dir)?;
        let root = workspace_storage(out_dir, workspace)?;

        let history = Builder::new()
            .prefix(".s-")
            .rand_bytes(ID_LENGTH)
            .tempfile_in(&root)?;
        let id = history
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix('.'))
            .context("could not generate session ID")?
            .to_owned();
        let mut repository = SessionRepository::open(history.path())?;
        repository.append(&Record::Session {
            workspace: workspace.to_owned(),
        })?;
        history.persist_noclobber(session_path(&root, &id)?)?;
        File::open(&root)?.sync_all()?;
        Ok(Self::new(id, repository))
    }

    pub(crate) fn resume(out_dir: &Path, workspace: &Path, id: &str) -> Result<Self> {
        let root = workspace_storage(out_dir, workspace)?;
        let history = session_path(&root, id)?;
        let saved_workspace =
            read_workspace(&history)?.with_context(|| format!("session {id:?} was not found"))?;
        ensure!(
            saved_workspace == workspace,
            "resume this session from its saved workspace {saved_workspace:?}"
        );

        let repository = SessionRepository::open(&history)?;
        let mut session = Self::new(id.to_owned(), repository);
        for record in session.repository.read()? {
            session.update_history(record);
        }
        session.recover_interrupted_calls()?;
        Ok(session)
    }

    pub(crate) fn list(out_dir: &Path) -> Result<Vec<SessionInfo>> {
        let files = match fs::read_dir(out_dir) {
            Ok(files) => files,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut entries = Vec::new();
        for entry in files {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".jsonl")) else {
                continue;
            };
            if valid_id(id)
                && entry.file_type()?.is_file()
                && let Some(workspace) = read_workspace(&entry.path())?
            {
                entries.push(SessionInfo {
                    id: id.to_owned(),
                    workspace,
                });
            }
        }
        entries.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        Ok(entries)
    }

    pub(crate) fn delete(out_dir: &Path, id: &str) -> Result<()> {
        let root = out_dir.canonicalize()?;
        let history = session_path(&root, id)?;
        ensure!(
            read_workspace(&history)?.is_some(),
            "session {id:?} was not found"
        );
        let _history_lock = SessionRepository::open(&history)?;
        fs::remove_file(&history)?;
        File::open(&root)?.sync_all()?;
        Ok(())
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

    fn recover_interrupted_calls(&mut self) -> Result<()> {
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
            Record::Session { .. } | Record::TurnFinished { .. } => {}
        }
    }
}

fn workspace_storage(out_dir: &Path, workspace: &Path) -> Result<PathBuf> {
    let root = out_dir.canonicalize()?;
    ensure!(
        !root.starts_with(workspace),
        "session storage must be outside the workspace"
    );
    Ok(root)
}

fn valid_id(id: &str) -> bool {
    id.strip_prefix("s-").is_some_and(|suffix| {
        suffix.len() == ID_LENGTH && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

fn session_path(root: &Path, id: &str) -> Result<PathBuf> {
    ensure!(valid_id(id), "invalid session ID {id:?}");
    Ok(root.join(format!("{id}.jsonl")))
}

fn read_workspace(path: &Path) -> Result<Option<PathBuf>> {
    match SessionRepository::read_header(path)? {
        Some(Record::Session { workspace }) => Ok(Some(workspace)),
        _ => Ok(None),
    }
}
