use std::fs::{self, DirBuilder, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use tempfile::Builder;

use crate::repositories::session::SessionRepository;
use crate::repositories::session_store::SessionStoreRepository;

use crate::session::{Session, SessionInfo};

const ID_LENGTH: usize = 16;

pub(crate) struct SessionStore {
    out_dir: PathBuf,
    repository: SessionStoreRepository,
    workspace: PathBuf,
}

impl SessionStore {
    pub(crate) fn new(
        out_dir: &Path,
        workspace: &Path,
        repository: SessionStoreRepository,
    ) -> Self {
        Self {
            out_dir: out_dir.to_owned(),
            repository,
            workspace: workspace.to_owned(),
        }
    }

    pub(crate) fn create(&self) -> Result<Session> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.out_dir)?;
        let root = self.out_dir.canonicalize()?;
        ensure!(
            !root.starts_with(&self.workspace),
            "session storage must be outside the workspace"
        );

        // The directory lock remains held when session.jsonl is replaced.
        let directory = File::open(&root)?;
        directory.lock()?;

        let history = Builder::new()
            .prefix("s-")
            .suffix(".jsonl")
            .rand_bytes(ID_LENGTH)
            .tempfile_in(&root)?;
        let id = history
            .path()
            .file_stem()
            .and_then(|name| name.to_str())
            .context("could not generate session ID")?;
        let info = SessionInfo {
            id: id.to_owned(),
            workspace: self.workspace.clone(),
        };
        let jsonl = SessionRepository::open(history.path())?;
        history.keep()?;
        self.repository.append(&info)?;
        directory.sync_all()?;

        Session::new(info, jsonl)
    }

    pub(crate) fn resume(&self, id: &str) -> Result<Session> {
        let root = self.out_dir.canonicalize()?;
        let directory = File::open(&root)?;
        directory.lock_shared()?;
        let info = self
            .repository
            .list()?
            .into_iter()
            .filter(|info| root.join(format!("{}.jsonl", info.id)).exists())
            .into_iter()
            .find(|info| info.id == id)
            .with_context(|| format!("session {id:?} was not found"))?;
        let workspace = &info.workspace;
        ensure!(
            workspace == &self.workspace && !root.starts_with(workspace),
            "resume this session from its saved workspace {workspace:?}"
        );

        let jsonl = SessionRepository::open(&root.join(format!("{id}.jsonl")))?;
        drop(directory);
        let mut session = Session::new(info, jsonl)?;
        session.recover_interrupted_calls()?;
        Ok(session)
    }

    pub(crate) fn list(out_dir: &Path) -> Result<Vec<SessionInfo>> {
        let mut entries = SessionStoreRepository::new(&out_dir.join("session.jsonl")).list()?;
        entries.retain(|info| out_dir.join(format!("{}.jsonl", info.id)).exists());
        entries.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        Ok(entries)
    }

    pub(crate) fn delete(out_dir: &Path, id: &str) -> Result<()> {
        let root = out_dir.canonicalize()?;
        let directory = File::open(&root)?;
        directory.lock()?;
        let entries = Self::list(&root)?;
        ensure!(
            entries.iter().any(|info| info.id == id),
            "session {id:?} was not found"
        );
        let history = root.join(format!("{id}.jsonl"));
        let _history_lock = SessionRepository::open(&history)?;
        fs::remove_file(&history)?;
        let repository = SessionStoreRepository::new(&root.join("session.jsonl"));
        repository.remove(id)?;
        directory.sync_all()?;
        Ok(())
    }
}
