use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, from_str, json};
use tempfile::NamedTempFile;

use super::{MAX_FILE_BYTES, Tool, join_workspace_path, resolve_workspace_path};

pub(crate) struct WriteTool;

#[derive(Deserialize)]
struct WriteArgs {
    path: PathBuf,
    content: String,
}

#[async_trait]
impl Tool for WriteTool {
    fn name(&self) -> &'static str {
        "write"
    }

    fn definition(&self) -> Value {
        json!({
            "type": "function",
            "name": self.name(),
            "description": "Create a new UTF-8 text file in an existing directory.",
            "strict": true,
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path relative to the working directory"},
                    "content": {"type": "string"},
                },
                "required": ["content", "path"],
                "additionalProperties": false,
            },
        })
    }

    async fn execute(&self, workspace: &Path, arguments: &str) -> Result<String> {
        let args: WriteArgs = from_str(arguments)?;
        let path = join_workspace_path(workspace, &args.path)?;
        ensure!(
            args.content.len() as u64 <= MAX_FILE_BYTES,
            "content exceeds 1 MiB"
        );
        let name = path.file_name().context("provide a file name")?;
        let parent =
            resolve_workspace_path(workspace, path.parent().context("file has no parent")?)?;
        let mut file = NamedTempFile::new_in(&parent)?;
        file.write_all(args.content.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist_noclobber(parent.join(name))
            .context("could not create file; use edit for an existing file")?;
        File::open(&parent)?.sync_all()?;
        Ok("File created.".to_owned())
    }
}
