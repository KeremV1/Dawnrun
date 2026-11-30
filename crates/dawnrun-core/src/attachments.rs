//! Job attachments (images, PDFs, any file).
//!
//! Added files are copied into the queue (`.data/ekler/<job id>/`) so the job keeps them even if the
//! originals move. When the job starts they are copied once more into its working folder
//! (`<cwd>/.dawnrun/ekler/`): both agents can read files there without asking, and a `.gitignore`
//! keeps them out of the user's repository.

use std::path::{Path, PathBuf};

use crate::error::Error;
use crate::manifest::{self, State};
use crate::paths::QueuePaths;

/// The job's attachment folder inside the queue.
pub fn store_dir(qp: &QueuePaths, id: &str) -> PathBuf {
    qp.data.join("attachments").join(id)
}

/// Where a manifest entry points: absolute paths as they are, names inside [`store_dir`].
pub fn resolve(qp: &QueuePaths, id: &str, entry: &str) -> PathBuf {
    let p = Path::new(entry);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        store_dir(qp, id).join(p)
    }
}

fn unique_in(dir: &Path, name: &str) -> String {
    if !dir.join(name).exists() {
        return name.to_string();
    }
    let p = Path::new(name);
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..).map(|n| format!("{stem} ({n}){ext}")).find(|c| !dir.join(c).exists()).expect("a free name")
}

#[derive(Debug, Default, serde::Serialize)]
pub struct AddResult {
    pub added: Vec<String>,
    pub skipped: Vec<String>,
}

/// Copies files into the job's attachment folder and lists them on the job. Only waiting or failed
/// jobs take attachments (a running agent would never see them). Folders are skipped.
pub fn add(qp: &QueuePaths, id: &str, paths: &[PathBuf]) -> Result<AddResult, Error> {
    let dir = store_dir(qp, id);
    manifest::update(qp, |m| -> Result<AddResult, Error> {
        let it = m.items.iter_mut().find(|i| i.id == id).ok_or_else(|| Error::NotFound(id.to_string()))?;
        if !matches!(it.state, State::Waiting | State::Failed) {
            return Err(Error::Busy(crate::i18n::tf("error.job_not_waiting", &[("id", id)])));
        }
        let mut res = AddResult::default();
        for src in paths {
            let leaf = src.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            if !src.is_file() || leaf.is_empty() {
                res.skipped.push(leaf);
                continue;
            }
            std::fs::create_dir_all(&dir)?;
            let name = unique_in(&dir, &leaf);
            std::fs::copy(src, dir.join(&name))?;
            it.attachments.push(name.clone());
            res.added.push(name);
        }
        Ok(res)
    })?
}

/// Takes one attachment off the job (and deletes the queue's copy).
pub fn remove(qp: &QueuePaths, id: &str, entry: &str) -> Result<(), Error> {
    manifest::update(qp, |m| -> Result<(), Error> {
        let it = m.items.iter_mut().find(|i| i.id == id).ok_or_else(|| Error::NotFound(id.to_string()))?;
        if it.state == State::Running {
            return Err(Error::Busy(crate::i18n::tf("error.job_running", &[("id", id)])));
        }
        let before = it.attachments.len();
        it.attachments.retain(|a| a != entry);
        if it.attachments.len() == before {
            return Err(Error::NotFound(entry.to_string()));
        }
        if !Path::new(entry).is_absolute() {
            let _ = std::fs::remove_file(store_dir(qp, id).join(entry));
        }
        Ok(())
    })?
}

/// Deletes the job's attachment folder (when the job leaves the queue).
pub fn forget(qp: &QueuePaths, id: &str) {
    let _ = std::fs::remove_dir_all(store_dir(qp, id));
}

/// Copies the job's attachments (plus `extra`, e.g. a PDF prompt) into `<cwd>/.dawnrun/ekler/` and
/// returns the paths the agent should read. A file that cannot be copied is passed by its own path;
/// a missing one is left out.
pub fn stage(qp: &QueuePaths, id: &str, entries: &[String], extra: Option<&Path>, cwd: &Path) -> Vec<PathBuf> {
    let srcs: Vec<PathBuf> = entries
        .iter()
        .map(|e| resolve(qp, id, e))
        .chain(extra.map(Path::to_path_buf))
        .filter(|p| p.is_file())
        .collect();
    if srcs.is_empty() {
        return srcs;
    }
    let root = cwd.join(".dawnrun");
    let dir = root.join("attachments");
    if std::fs::create_dir_all(&dir).is_err() {
        return srcs;
    }
    let ignore = root.join(".gitignore");
    if !ignore.exists() {
        let _ = std::fs::write(&ignore, "# Dawnrun: copies of job attachments\n*\n");
    }
    srcs.into_iter()
        .map(|src| {
            let name = src.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let dest = dir.join(&name);
            // Same name from an earlier run: overwrite (it is the same job's file, maybe updated).
            match std::fs::copy(&src, &dest) {
                Ok(_) => std::path::absolute(&dest).unwrap_or(dest),
                Err(_) => src,
            }
        })
        .collect()
}
