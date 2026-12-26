use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::{Serialize, de::DeserializeOwned};

pub(crate) struct SessionRepository {
    file: File,
    failed: bool,
}

impl SessionRepository {
    pub(crate) fn read_header<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).with_context(|| format!("could not open {path:?}")),
        };
        let mut line = Vec::new();
        BufReader::with_capacity(512, file).read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            return Ok(None);
        }
        serde_json::from_slice(&line)
            .map(Some)
            .with_context(|| format!("invalid session header in {path:?}"))
    }

    pub(crate) fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(path)
            .with_context(|| format!("could not open {path:?}"))?;
        file.try_lock()
            .with_context(|| format!("could not lock {path:?}"))?;
        Ok(Self {
            file,
            failed: false,
        })
    }

    pub(crate) fn read<T: DeserializeOwned>(&mut self) -> Result<Vec<T>> {
        self.file.rewind()?;
        let mut bytes = Vec::new();
        self.file.read_to_end(&mut bytes)?;
        let complete = bytes
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |i| i + 1);
        let records = bytes[..complete]
            .split_inclusive(|&byte| byte == b'\n')
            .map(|line| serde_json::from_slice(line).context("invalid session record"))
            .collect::<Result<Vec<_>>>()?;
        if complete != bytes.len() {
            self.file.set_len(complete as u64)?;
            self.file.sync_data()?;
        }
        Ok(records)
    }

    pub(crate) fn append(&mut self, record: &impl Serialize) -> Result<()> {
        ensure!(
            !self.failed,
            "session write failed; reopen the session to recover"
        );
        let mut line = serde_json::to_vec(record)?;
        line.push(b'\n');
        let result = self
            .file
            .write_all(&line)
            .and_then(|()| self.file.sync_data());
        self.failed = result.is_err();
        result.context("could not save session history")
    }
}
