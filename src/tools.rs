mod edit;
mod read;
mod sandbox;
mod shell;
mod write;

use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use serde_json::Value;

pub(crate) use self::{edit::EditTool, read::ReadTool, shell::ShellTool, write::WriteTool};

const MAX_FILE_BYTES: u64 = 1024 * 1024;

#[async_trait]
pub(crate) trait Tool: Sync {
    fn name(&self) -> &'static str;
    fn definition(&self) -> Value;
    async fn execute(&self, workspace: &Path, arguments: &str) -> Result<String>;
}

fn protected_name(name: &std::ffi::OsStr) -> bool {
    let name = name.as_encoded_bytes();
    matches!(
        name,
        b".env" | b".netrc" | b".git-credentials" | b".pypirc" | b"id_ed25519" | b"id_rsa"
    ) || (name.starts_with(b".env.") && name != b".env.sample")
}

fn join_workspace_path(workspace: &Path, relative: &Path) -> Result<PathBuf> {
    ensure!(
        relative.file_name().is_some()
            && relative.components().all(|part| match part {
                Component::Normal(name) => !protected_name(name),
                Component::CurDir => true,
                _ => false,
            }),
        "provide a relative file path in the working directory (excluding protected credential files)"
    );
    Ok(workspace.join(relative))
}

fn resolve_workspace_path(workspace: &Path, path: &Path) -> Result<PathBuf> {
    let path = path
        .canonicalize()
        .with_context(|| format!("could not open {}", path.display()))?;
    let relative = path
        .strip_prefix(workspace)
        .context("path is outside the working directory")?;
    ensure!(
        !relative
            .components()
            .any(|part| protected_name(part.as_os_str())),
        "protected credential files are unavailable to file tools"
    );
    Ok(path)
}

pub(crate) fn read_scoped_text(workspace: &Path, path: &Path) -> Result<String> {
    read_text(&resolve_workspace_path(workspace, path)?)
}

fn read_text(path: &Path) -> Result<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "path is not a regular file");
    ensure!(
        metadata.nlink() == 1,
        "files with hard links are unavailable to file tools"
    );
    ensure!(metadata.len() <= MAX_FILE_BYTES, "file exceeds 1 MiB");
    let mut text = String::new();
    file.take(MAX_FILE_BYTES + 1).read_to_string(&mut text)?;
    ensure!(text.len() as u64 <= MAX_FILE_BYTES, "file exceeds 1 MiB");
    Ok(text)
}
