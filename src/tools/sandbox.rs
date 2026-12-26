use std::fs;
use std::path::Path;

use anyhow::{Result, ensure};
use tokio::process::Command;

#[cfg(target_os = "linux")]
pub(super) fn command(workspace: &Path, shell: &str) -> Result<Command> {
    ensure!(
        workspace.parent().is_some(),
        "choose a project directory for shell"
    );
    let mut command = Command::new("/usr/bin/bwrap");
    command
        .env_clear()
        .envs([
            ("HOME", "/tmp"),
            ("PATH", "/usr/bin:/bin"),
            ("LANG", "C.UTF-8"),
        ])
        .args([
            "--unshare-user",
            "--disable-userns",
            "--unshare-pid",
            "--unshare-ipc",
        ])
        .args(["--new-session", "--die-with-parent"])
        .args(["--ro-bind", "/usr", "/usr"]);

    for path in ["/etc/resolv.conf", "/etc/ssl/certs"] {
        command.args(["--ro-bind-try", path, path]);
    }

    for path in ["/bin", "/sbin", "/lib", "/lib64", "/lib32"] {
        if let Ok(target) = fs::read_link(path) {
            command.arg("--symlink").arg(target).arg(path);
        } else {
            command.args(["--ro-bind-try", path, path]);
        }
    }

    command
        .args(["--proc", "/proc", "--remount-ro", "/proc"])
        .args(["--dev", "/dev", "--remount-ro", "/dev"])
        .args(["--tmpfs", "/tmp", "--bind"])
        .arg(workspace)
        .arg("/workspace")
        .args(["--remount-ro", "/", "--chdir", "/workspace"])
        .args(["--", "/bin/sh", "-c", shell]);
    Ok(command)
}
