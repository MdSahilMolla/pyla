//! Atomic multi-file change sets.
//!
//! A [`ChangeSet`] groups every file edit, creation and deletion that one refactor or
//! migration step needs. It is applied all-or-nothing: every precondition is checked
//! before the first byte is written, each file is replaced through a temp file and
//! rename, and any failure restores every file that was already touched.

use crate::{source_hash, unified_diff, Patch, PatchError};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileChange {
    /// Replace an existing file whose current contents hash to `expected_source_hash`.
    Edit(Patch),
    /// Create a file that must not exist yet.
    Create { path: PathBuf, contents: String },
    /// Delete an existing file whose current contents hash to `expected_source_hash`.
    Delete {
        path: PathBuf,
        expected_source_hash: u64,
    },
}

impl FileChange {
    pub fn path(&self) -> &Path {
        match self {
            Self::Edit(patch) => &patch.file,
            Self::Create { path, .. } | Self::Delete { path, .. } => path,
        }
    }

    fn after(&self) -> Option<&str> {
        match self {
            Self::Edit(patch) => Some(&patch.replacement),
            Self::Create { contents, .. } => Some(contents),
            Self::Delete { .. } => None,
        }
    }

    fn with_path(&self, path: PathBuf) -> Self {
        match self {
            Self::Edit(patch) => Self::Edit(Patch {
                file: path,
                ..patch.clone()
            }),
            Self::Create { contents, .. } => Self::Create {
                path,
                contents: contents.clone(),
            },
            Self::Delete {
                expected_source_hash,
                ..
            } => Self::Delete {
                path,
                expected_source_hash: *expected_source_hash,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeSet {
    /// Deterministic id derived from the rule, description and every change.
    pub id: String,
    pub rule_id: String,
    pub description: String,
    pub changes: Vec<FileChange>,
}

/// One file as it was before and after a committed change set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedFile {
    pub path: PathBuf,
    /// `None` when the change set created the file.
    pub before: Option<String>,
    /// `None` when the change set deleted the file.
    pub after: Option<String>,
}

impl ChangeSet {
    pub fn new(
        rule_id: impl Into<String>,
        description: impl Into<String>,
        changes: Vec<FileChange>,
    ) -> Self {
        let rule_id = rule_id.into();
        let description = description.into();
        let mut fingerprint = Vec::new();
        fingerprint.extend_from_slice(rule_id.as_bytes());
        fingerprint.push(0);
        fingerprint.extend_from_slice(description.as_bytes());
        for change in &changes {
            fingerprint.push(0);
            fingerprint.extend_from_slice(change.path().to_string_lossy().as_bytes());
            fingerprint.push(0);
            fingerprint.extend_from_slice(change.after().unwrap_or("\u{0}deleted").as_bytes());
        }
        Self {
            id: format!("cs-{:016x}", source_hash(&fingerprint)),
            rule_id,
            description,
            changes,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.changes.iter().map(FileChange::path)
    }

    /// Maps every path under `from` to the same relative path under `to`, e.g. to
    /// replay a change set planned against the main checkout inside a worktree.
    pub fn rebase(&self, from: &Path, to: &Path) -> Result<Self, PatchError> {
        let canonical_from = from.canonicalize().ok();
        let changes = self
            .changes
            .iter()
            .map(|change| {
                let path = change.path();
                let relative = path
                    .strip_prefix(from)
                    .ok()
                    .map(Path::to_path_buf)
                    .or_else(|| {
                        let root = canonical_from.as_deref()?;
                        canonical(path)?
                            .strip_prefix(root)
                            .ok()
                            .map(Path::to_path_buf)
                    })
                    .ok_or_else(|| PatchError::OutsideRoot {
                        path: path.to_path_buf(),
                    })?;
                Ok(change.with_path(to.join(relative)))
            })
            .collect::<Result<Vec<_>, PatchError>>()?;
        Ok(Self {
            id: self.id.clone(),
            rule_id: self.rule_id.clone(),
            description: self.description.clone(),
            changes,
        })
    }

    /// Unified diff of every change against the files currently on disk.
    pub fn diff(&self) -> Result<String, PatchError> {
        let mut output = String::new();
        for change in &self.changes {
            let path = change.path();
            let label = display_path(path);
            let current = match change {
                FileChange::Create { .. } => String::new(),
                _ => read_text(path)?,
            };
            let (old_label, new_label) = match change {
                FileChange::Create { .. } => ("/dev/null".to_string(), format!("b/{label}")),
                FileChange::Delete { .. } => (format!("a/{label}"), "/dev/null".to_string()),
                FileChange::Edit(_) => (format!("a/{label}"), format!("b/{label}")),
            };
            output.push_str(&unified_diff(
                &current,
                change.after().unwrap_or_default(),
                &old_label,
                &new_label,
            ));
        }
        Ok(output)
    }

    /// Checks every precondition without writing anything.
    pub fn preflight(&self) -> Result<(), PatchError> {
        let mut seen = BTreeSet::new();
        for change in &self.changes {
            let path = change.path();
            let key = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
            if !seen.insert(key) {
                return Err(PatchError::Duplicate {
                    path: path.to_path_buf(),
                });
            }
            match change {
                FileChange::Edit(Patch {
                    expected_source_hash,
                    ..
                })
                | FileChange::Delete {
                    expected_source_hash,
                    ..
                } => check_hash(path, *expected_source_hash)?,
                FileChange::Create { .. } => {
                    if fs::symlink_metadata(path).is_ok() {
                        return Err(PatchError::AlreadyExists {
                            path: path.to_path_buf(),
                        });
                    }
                }
            }
        }
        Ok(())
    }

    /// Applies every change. On error, files already changed are restored before the
    /// error is returned, so the tree is left exactly as it was.
    pub fn begin(&self) -> Result<ChangeSetTransaction, PatchError> {
        self.preflight()?;
        let mut transaction = ChangeSetTransaction {
            applied: Vec::new(),
            finished: false,
        };
        for change in &self.changes {
            if let Err(error) = transaction.apply_one(change) {
                transaction.finished = true;
                transaction.restore()?;
                return Err(error);
            }
        }
        Ok(transaction)
    }

    /// Applies and commits in one step.
    pub fn apply(&self) -> Result<Vec<AppliedFile>, PatchError> {
        Ok(self.begin()?.commit())
    }
}

struct Applied {
    path: PathBuf,
    before: Option<Vec<u8>>,
    after: Option<String>,
    created_dirs: Vec<PathBuf>,
}

/// Live change set. Call [`commit`](Self::commit) to keep the changes; dropping it or
/// calling [`rollback`](Self::rollback) restores every touched file.
pub struct ChangeSetTransaction {
    applied: Vec<Applied>,
    finished: bool,
}

impl ChangeSetTransaction {
    fn apply_one(&mut self, change: &FileChange) -> Result<(), PatchError> {
        let path = change.path().to_path_buf();
        match change {
            FileChange::Edit(patch) => {
                let before = read_checked(&path, patch.expected_source_hash)?;
                atomic_write(&path, patch.replacement.as_bytes()).map_err(|source| {
                    PatchError::Write {
                        path: path.clone(),
                        source,
                    }
                })?;
                self.applied.push(Applied {
                    path,
                    before: Some(before),
                    after: Some(patch.replacement.clone()),
                    created_dirs: Vec::new(),
                });
            }
            FileChange::Create { contents, .. } => {
                if fs::symlink_metadata(&path).is_ok() {
                    return Err(PatchError::AlreadyExists { path });
                }
                let created_dirs = create_parents(&path).map_err(|source| PatchError::Write {
                    path: path.clone(),
                    source,
                })?;
                // Record before writing so a failed write still removes new directories.
                self.applied.push(Applied {
                    path: path.clone(),
                    before: None,
                    after: Some(contents.clone()),
                    created_dirs,
                });
                atomic_write(&path, contents.as_bytes())
                    .map_err(|source| PatchError::Write { path, source })?;
            }
            FileChange::Delete {
                expected_source_hash,
                ..
            } => {
                let before = read_checked(&path, *expected_source_hash)?;
                fs::remove_file(&path).map_err(|source| PatchError::Write {
                    path: path.clone(),
                    source,
                })?;
                self.applied.push(Applied {
                    path,
                    before: Some(before),
                    after: None,
                    created_dirs: Vec::new(),
                });
            }
        }
        Ok(())
    }

    /// Paths touched so far, in application order.
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.applied.iter().map(|applied| applied.path.as_path())
    }

    /// Keeps the changes and returns a before/after record for history and undo.
    pub fn commit(mut self) -> Vec<AppliedFile> {
        self.finished = true;
        std::mem::take(&mut self.applied)
            .into_iter()
            .map(|applied| AppliedFile {
                path: applied.path,
                before: applied
                    .before
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
                after: applied.after,
            })
            .collect()
    }

    pub fn rollback(mut self) -> Result<(), PatchError> {
        self.finished = true;
        self.restore()
    }

    fn restore(&mut self) -> Result<(), PatchError> {
        let mut first_error = None;
        for applied in std::mem::take(&mut self.applied).into_iter().rev() {
            let result = match &applied.before {
                Some(bytes) => atomic_write(&applied.path, bytes),
                None => match fs::remove_file(&applied.path) {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                    _ => Ok(()),
                },
            };
            if let Err(source) = result {
                first_error.get_or_insert(PatchError::Rollback {
                    path: applied.path.clone(),
                    source,
                });
            }
            for dir in applied.created_dirs.iter().rev() {
                let _ = fs::remove_dir(dir);
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

impl Drop for ChangeSetTransaction {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.restore();
        }
    }
}

/// Canonical form of `path`, or of its parent joined with the file name when the file
/// does not exist yet.
fn canonical(path: &Path) -> Option<PathBuf> {
    path.canonicalize().ok().or_else(|| {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        Some(canonical(parent)?.join(path.file_name()?))
    })
}

/// Path relative to the current directory when possible, for readable diffs.
fn display_path(path: &Path) -> String {
    std::env::current_dir()
        .ok()
        .and_then(|cwd| path.strip_prefix(cwd).ok().map(Path::to_path_buf))
        .unwrap_or_else(|| path.to_path_buf())
        .display()
        .to_string()
}

fn read_text(path: &Path) -> Result<String, PatchError> {
    fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .map_err(|source| PatchError::Read {
            path: path.to_path_buf(),
            source,
        })
}

fn read_checked(path: &Path, expected: u64) -> Result<Vec<u8>, PatchError> {
    let bytes = fs::read(path).map_err(|source| PatchError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    if source_hash(&bytes) != expected {
        return Err(PatchError::Conflict {
            path: path.to_path_buf(),
        });
    }
    Ok(bytes)
}

fn check_hash(path: &Path, expected: u64) -> Result<(), PatchError> {
    read_checked(path, expected).map(|_| ())
}

/// Creates missing parent directories and returns the ones it created, outermost first.
fn create_parents(path: &Path) -> io::Result<Vec<PathBuf>> {
    let mut missing = Vec::new();
    let mut current = path.parent();
    while let Some(dir) = current {
        if dir.as_os_str().is_empty() || dir.exists() {
            break;
        }
        missing.push(dir.to_path_buf());
        current = dir.parent();
    }
    missing.reverse();
    for dir in &missing {
        fs::create_dir(dir)?;
    }
    Ok(missing)
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Writes through a sibling temp file and renames it into place, keeping the target's
/// permissions. Readers see either the old or the new contents, never a partial file.
pub(crate) fn atomic_write(path: &Path, contents: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?
        .to_string_lossy();
    let temporary = parent.join(format!(
        ".{name}.pyla-tmp-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let permissions = fs::metadata(path)
        .ok()
        .map(|metadata| metadata.permissions());
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        if let Some(permissions) = permissions {
            fs::set_permissions(&temporary, permissions)?;
        }
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pyla-cs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn edit(path: &Path, replacement: &str) -> FileChange {
        let source = fs::read_to_string(path).unwrap();
        FileChange::Edit(Patch::from_source(
            path.to_path_buf(),
            &source,
            replacement.into(),
            "test".into(),
        ))
    }

    #[test]
    fn conflict_in_any_file_changes_nothing() {
        let dir = scratch("conflict");
        let (a, b) = (dir.join("a.py"), dir.join("b.py"));
        fs::write(&a, "a = 1\n").unwrap();
        fs::write(&b, "b = 1\n").unwrap();
        let set = ChangeSet::new(
            "T",
            "t",
            vec![
                edit(&a, "a = 2\n"),
                edit(&b, "b = 2\n"),
                FileChange::Create {
                    path: dir.join("new/c.py"),
                    contents: "c = 1\n".into(),
                },
            ],
        );
        fs::write(&b, "b = changed\n").unwrap();
        assert!(matches!(set.begin(), Err(PatchError::Conflict { .. })));
        assert_eq!(fs::read_to_string(&a).unwrap(), "a = 1\n");
        assert!(!dir.join("new").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failure_mid_apply_restores_every_file() {
        let dir = scratch("midway");
        let a = dir.join("a.rs");
        fs::write(&a, "fn a() {}\n").unwrap();
        let blocker = dir.join("blocker");
        fs::write(&blocker, "file, not a directory").unwrap();
        let set = ChangeSet::new(
            "T",
            "t",
            vec![
                edit(&a, "fn b() {}\n"),
                FileChange::Create {
                    path: dir.join("fresh/x.rs"),
                    contents: "x".into(),
                },
                // Parent is a regular file, so this write fails after the others applied.
                FileChange::Create {
                    path: blocker.join("y.rs"),
                    contents: "y".into(),
                },
            ],
        );
        assert!(set.begin().is_err());
        assert_eq!(fs::read_to_string(&a).unwrap(), "fn a() {}\n");
        assert!(!dir.join("fresh").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn drop_without_commit_rolls_back_and_commit_keeps() {
        let dir = scratch("drop");
        let a = dir.join("a.cpp");
        fs::write(&a, "int a();\n").unwrap();
        drop(
            ChangeSet::new("T", "t", vec![edit(&a, "int b();\n")])
                .begin()
                .unwrap(),
        );
        assert_eq!(fs::read_to_string(&a).unwrap(), "int a();\n");

        let applied = ChangeSet::new("T", "t", vec![edit(&a, "int b();\n")])
            .apply()
            .unwrap();
        assert_eq!(fs::read_to_string(&a).unwrap(), "int b();\n");
        assert_eq!(applied[0].before.as_deref(), Some("int a();\n"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn duplicate_paths_and_existing_creates_are_rejected() {
        let dir = scratch("dupe");
        let a = dir.join("a.py");
        fs::write(&a, "x\n").unwrap();
        let dupe = ChangeSet::new("T", "t", vec![edit(&a, "y\n"), edit(&a, "z\n")]);
        assert!(matches!(dupe.begin(), Err(PatchError::Duplicate { .. })));
        let exists = ChangeSet::new(
            "T",
            "t",
            vec![FileChange::Create {
                path: a.clone(),
                contents: "new".into(),
            }],
        );
        assert!(matches!(
            exists.begin(),
            Err(PatchError::AlreadyExists { .. })
        ));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rebase_and_diff() {
        let dir = scratch("rebase");
        let a = dir.join("src/a.py");
        fs::create_dir_all(a.parent().unwrap()).unwrap();
        fs::write(&a, "def f():\n    return 1\n").unwrap();
        let set = ChangeSet::new("T", "t", vec![edit(&a, "def g():\n    return 1\n")]);
        let diff = set.diff().unwrap();
        assert!(diff.contains("-def f():\n+def g():\n"), "{diff}");
        let moved = set.rebase(&dir, Path::new("/elsewhere")).unwrap();
        assert_eq!(moved.changes[0].path(), Path::new("/elsewhere/src/a.py"));
        assert!(set.rebase(Path::new("/nope"), Path::new("/x")).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
