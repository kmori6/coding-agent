use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, from_str, json};

use super::{Tool, join_workspace_path, read_scoped_text};

pub(crate) struct ReadTool;

#[derive(Deserialize)]
struct ReadArgs {
    path: PathBuf,
    start_line: usize,
    line_count: usize,
}

#[async_trait]
impl Tool for ReadTool {
    fn name(&self) -> &'static str {
        "read"
    }

    fn definition(&self) -> Value {
        json!({
            "type": "function",
            "name": self.name(),
            "description": "Read a UTF-8 text file with line numbers.",
            "strict": true,
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Workspace-relative file path"},
                    "start_line": {"type": "integer", "description": "First line, starting at 1"},
                    "line_count": {"type": "integer", "description": "1–200 file lines"},
                },
                "required": ["line_count", "path", "start_line"],
                "additionalProperties": false,
            },
        })
    }

    async fn execute(&self, workspace: &Path, arguments: &str) -> Result<String> {
        let args: ReadArgs = from_str(arguments)?;
        ensure!(args.start_line > 0, "start_line must be at least 1");
        ensure!(
            (1..=200).contains(&args.line_count),
            "line_count must be 1–200"
        );
        let path = join_workspace_path(workspace, &args.path)?;
        let workspace = workspace.to_owned();
        let text =
            tokio::task::spawn_blocking(move || read_scoped_text(&workspace, &path)).await??;

        let lines = text
            .split_terminator('\n')
            .enumerate()
            .skip(args.start_line - 1)
            .take(args.line_count)
            .map(|(index, line)| format!("{} | {line}\n", index + 1))
            .collect::<String>();
        if lines.is_empty() {
            return Ok("No lines in the requested range.".to_owned());
        }
        Ok(lines)
    }
}
