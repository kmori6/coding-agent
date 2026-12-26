use std::path::Path;
use std::process::Stdio;

use super::{Tool, sandbox};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, from_str, json};
use tokio::io::{AsyncRead, AsyncReadExt};

const MAX_CAPTURE_BYTES: usize = 512 * 1024;

pub(crate) struct ShellTool;

#[derive(Deserialize)]
struct ShellArgs {
    command: String,
}

#[async_trait]
impl Tool for ShellTool {
    fn name(&self) -> &'static str {
        "shell"
    }

    fn definition(&self) -> Value {
        json!({
            "type": "function",
            "name": self.name(),
            "description": "Run a shell command in the working directory. Returns stdout, stderr, and exit status.",
            "strict": true,
            "parameters": {
                "type": "object",
                "properties": {"command": {"type": "string"}},
                "required": ["command"],
                "additionalProperties": false,
            },
        })
    }

    async fn execute(&self, workspace: &Path, arguments: &str) -> Result<String> {
        let args: ShellArgs = from_str(arguments)?;
        ensure!(!args.command.trim().is_empty(), "provide a shell command");
        ensure!(
            !args.command.contains('\0'),
            "shell command contains a NUL byte"
        );
        let workspace = workspace.to_owned();
        let mut command = sandbox::command(&workspace, &args.command)?;
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("could not start Bubblewrap; install it to use shell")?;
        let stdout = child.stdout.take().context("shell stdout is unavailable")?;
        let stderr = child.stderr.take().context("shell stderr is unavailable")?;

        let (status, stdout, stderr) =
            tokio::try_join!(child.wait(), capture(stdout), capture(stderr))
                .context("could not collect command output")?;

        let output = format!("{status}\nstdout:\n{stdout}\nstderr:\n{stderr}");
        ensure!(status.success(), "{output}");
        Ok(output)
    }
}

async fn capture(mut stream: impl AsyncRead + Unpin) -> std::io::Result<String> {
    let mut saved = Vec::new();
    let mut buffer = [0; 4096];
    let mut truncated = false;
    loop {
        let size = stream.read(&mut buffer).await?;
        if size == 0 {
            break;
        }
        let keep = size.min(MAX_CAPTURE_BYTES - saved.len());
        saved.extend_from_slice(&buffer[..keep]);
        truncated |= keep < size;
    }
    let mut text = String::from_utf8_lossy(&saved).into_owned();
    if truncated {
        text.push_str("\n[Output beyond the 512 KiB capture limit was omitted.]");
    }
    Ok(text)
}
