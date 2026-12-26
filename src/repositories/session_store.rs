use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tempfile::NamedTempFile;

use crate::session::SessionInfo;

pub(crate) struct SessionStoreRepository {
    path: PathBuf,
}

impl SessionStoreRepository {
    pub(crate) fn new(path: &Path) -> Self {
        Self { path: path.into() }
    }

    pub(crate) fn list(&self) -> Result<Vec<SessionInfo>> {
        match std::fs::read_to_string(&self.path) {
            Ok(contents) => contents
                .lines()
                .map(|line| serde_json::from_str(line).context("invalid session index"))
                .collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error).context("could not read session index"),
        }
    }

    pub(crate) fn replace(&self, entries: &[SessionInfo]) -> Result<()> {
        let parent = self
            .path
            .parent()
            .context("session index path has no parent")?;
        let mut file = NamedTempFile::new_in(parent)?;
        for entry in entries {
            serde_json::to_writer(file.as_file_mut(), entry)?;
            use std::io::Write;
            file.write_all(b"\n")?;
        }
        file.as_file().sync_all()?;
        file.persist(&self.path)?;
        Ok(())
    }

    pub(crate) fn append(&self, entry: &SessionInfo) -> Result<()> {
        let mut entries = self.list()?;
        entries.push(entry.clone());
        self.replace(&entries)
    }

    pub(crate) fn remove(&self, id: &str) -> Result<()> {
        let mut entries = self.list()?;
        entries.retain(|entry| entry.id != id);
        self.replace(&entries)
    }
}
