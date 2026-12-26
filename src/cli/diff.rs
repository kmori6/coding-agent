use std::ffi::OsStr;
use std::io::{BufWriter, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Output, Stdio};

use anyhow::{Context, Result, ensure};
use tempfile::NamedTempFile;
use tokio::process::{Child, Command};

pub(super) async fn collect(workspace: &Path, path: Option<&Path>) -> Result<String> {
    if let Some(path) = path {
        ensure!(
            path.components()
                .all(|part| matches!(part, Component::CurDir | Component::Normal(_))),
            "use a path relative to the Git repository root"
        );
    }

    let root = git(workspace)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .await;
    let root = output(root, false).context("/diff requires a Git workspace")?;
    let root = Path::new(OsStr::from_bytes(
        root.stdout.strip_suffix(b"\n").unwrap_or(&root.stdout),
    ));

    let mut tracked = git(root);
    tracked.args([
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--unified=3",
        "HEAD",
        "--",
    ]);
    tracked.args(path);
    let mut untracked = git(root);
    untracked.args(["ls-files", "--others", "--exclude-standard", "-z", "--"]);
    untracked.args(path);
    let (tracked, untracked) = tokio::join!(tracked.output(), untracked.output());
    let tracked = output(tracked, false)?;
    let untracked = output(untracked, false)?;
    let mut patch = String::from_utf8_lossy(&tracked.stdout).into_owned();
    for file in untracked
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        let untracked = git(root)
            .args([
                "diff",
                "--no-index",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--unified=3",
                "--",
                "/dev/null",
            ])
            .arg(OsStr::from_bytes(file))
            .output()
            .await;
        patch.push_str(&String::from_utf8_lossy(&output(untracked, true)?.stdout));
    }
    Ok(patch)
}

pub(super) async fn prepare(
    workspace: PathBuf,
    path: Option<PathBuf>,
) -> Result<Option<NamedTempFile>> {
    let patch = collect(&workspace, path.as_deref()).await?;
    if patch.is_empty() {
        return Ok(None);
    }
    tokio::task::spawn_blocking(move || {
        let mut file = NamedTempFile::new()?;
        let mut writer = BufWriter::new(file.as_file_mut());
        for line in patch.split_inclusive('\n') {
            let line = line.strip_suffix('\n').unwrap_or(line);
            let text = if line.contains(unsafe_control) {
                std::borrow::Cow::Owned(line.replace(unsafe_control, "�"))
            } else {
                std::borrow::Cow::Borrowed(line)
            };
            let color = if line.starts_with('+') && !line.starts_with("+++") {
                "\x1b[32m"
            } else if line.starts_with('-') && !line.starts_with("---") {
                "\x1b[31m"
            } else if line.starts_with("@@") {
                "\x1b[36m"
            } else {
                ""
            };
            if color.is_empty() {
                writeln!(writer, "{text}")?;
            } else {
                writeln!(writer, "{color}{text}\x1b[0m")?;
            }
        }
        writer.flush()?;
        drop(writer);
        Ok(Some(file))
    })
    .await?
}

pub(super) fn page(path: &Path) -> Result<Child> {
    Command::new("less")
        .args(["-R", "-X", "-Ps↑↓ スクロール    q 会話に戻る", "--"])
        .arg(path)
        .env_remove("LESS")
        .env_remove("LESSSECURE_ALLOW")
        .env("LESSSECURE", "1")
        .kill_on_drop(true)
        .spawn()
        .context("could not start less; install it to use /diff")
}

pub(super) fn unsafe_control(character: char) -> bool {
    character.is_control() && !matches!(character, '\n' | '\t')
}

fn git(workspace: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(workspace)
        .args(["--no-pager", "--literal-pathspecs"])
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

fn output(result: std::io::Result<Output>, allow_difference: bool) -> Result<Output> {
    let output = result.context("could not run git")?;
    ensure!(
        output.status.success() || (allow_difference && output.status.code() == Some(1)),
        "git failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::collect;

    #[tokio::test]
    async fn collects_tracked_and_untracked_diffs() {
        let workspace = tempfile::tempdir().unwrap();
        git(workspace.path(), ["init"]);
        git(
            workspace.path(),
            ["config", "user.email", "daiku@example.invalid"],
        );
        git(workspace.path(), ["config", "user.name", "Daiku Test"]);
        fs::write(workspace.path().join("tracked.txt"), "before\n").unwrap();
        git(workspace.path(), ["add", "tracked.txt"]);
        git(workspace.path(), ["commit", "-m", "initial"]);

        fs::write(workspace.path().join("tracked.txt"), "after\n").unwrap();
        fs::write(workspace.path().join("new.txt"), "created\n").unwrap();

        let patch = collect(workspace.path(), None).await.unwrap();
        assert!(patch.contains("a/tracked.txt b/tracked.txt"));
        assert!(patch.contains("-before\n+after"));
        assert!(patch.contains("a/new.txt b/new.txt"));
        assert!(patch.contains("+created"));
    }

    fn git<const N: usize>(workspace: &std::path::Path, args: [&str; N]) {
        let output = std::process::Command::new("git")
            .current_dir(workspace)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
