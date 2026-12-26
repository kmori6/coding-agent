use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, from_str, json};
use tempfile::NamedTempFile;

use super::{Tool, join_workspace_path, read_text, resolve_workspace_path};

pub(crate) struct EditTool;

#[derive(Deserialize)]
struct EditArgs {
    path: PathBuf,
    old_text: String,
    new_text: String,
}

#[async_trait]
impl Tool for EditTool {
    fn name(&self) -> &'static str {
        "edit"
    }

    fn definition(&self) -> Value {
        json!({
            "type": "function",
            "name": self.name(),
            "description": "Replace exactly one occurrence of existing text in a file.",
            "strict": true,
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path relative to the working directory"},
                    "old_text": {"type": "string"},
                    "new_text": {"type": "string"},
                },
                "required": ["new_text", "old_text", "path"],
                "additionalProperties": false,
            },
        })
    }

    async fn execute(&self, workspace: &Path, arguments: &str) -> Result<String> {
        let args: EditArgs = from_str(arguments)?;
        let path = join_workspace_path(workspace, &args.path)?;
        ensure!(!args.old_text.is_empty(), "old_text must not be empty");
        let path = resolve_workspace_path(workspace, &path)?;
        let mut text = read_text(&path)?;
        let start = text
            .find(&args.old_text)
            .context("old_text was not found")?;
        let next_start = start + args.old_text.chars().next().unwrap().len_utf8();
        ensure!(
            !text[next_start..].contains(&args.old_text),
            "old_text matches more than once; include surrounding text"
        );
        text.replace_range(start..start + args.old_text.len(), &args.new_text);

        let parent = path.parent().context("file has no parent")?;
        let mut file = NamedTempFile::new_in(parent)?;
        file.as_file()
            .set_permissions(fs::metadata(&path)?.permissions())?;
        file.write_all(text.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(&path).context("could not replace file")?;
        fs::File::open(parent)?.sync_all()?;
        Ok("File edited.".to_owned())
    }
}
