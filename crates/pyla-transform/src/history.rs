//! Persistent change history (`.pyla/history.json`) with rule statistics and undo.
//!
//! Every committed change set stores its before/after file contents under
//! `.pyla/history/<id>.json`. Undo builds the inverse change set from that record, so
//! it goes through the same hash checks: if a file was edited after the change set
//! was applied, undo reports a conflict instead of discarding that edit.

use crate::RuleStats;
use crate::{changeset::atomic_write, source_hash, AppliedFile, ChangeSet, FileChange, Patch};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    /// Applied and validated with the native toolchain.
    Validated,
    /// Applied without validation (validation skipped or unavailable and allowed).
    Applied,
    /// Rejected by validation and rolled back; nothing changed.
    RolledBack { reason: String },
    /// Applied earlier and later reverted with `pyla undo`.
    Undone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: String,
    pub rule_id: String,
    pub description: String,
    pub timestamp: u64,
    pub outcome: Outcome,
    pub files: Vec<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct History {
    pub entries: Vec<HistoryEntry>,
    pub rule_stats: BTreeMap<String, RuleStats>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    id: String,
    files: Vec<AppliedFile>,
}

/// History stored in `<project>/.pyla/`.
#[derive(Debug, Clone)]
pub struct HistoryStore {
    dir: PathBuf,
}

impl HistoryStore {
    pub fn new(project_root: &Path) -> Self {
        Self {
            dir: project_root.join(".pyla"),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn index_path(&self) -> PathBuf {
        self.dir.join("history.json")
    }

    fn record_path(&self, id: &str) -> PathBuf {
        self.dir.join("history").join(format!("{id}.json"))
    }

    pub fn load(&self) -> io::Result<History> {
        match fs::read_to_string(self.index_path()) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(History::default()),
            Err(error) => Err(error),
        }
    }

    fn save(&self, history: &History) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let text = serde_json::to_string_pretty(history).map_err(io::Error::other)?;
        atomic_write(&self.index_path(), text.as_bytes())
    }

    /// Records a committed change set and its before/after contents.
    pub fn record_applied(
        &self,
        changeset: &ChangeSet,
        applied: &[AppliedFile],
        validated: bool,
    ) -> io::Result<()> {
        fs::create_dir_all(self.dir.join("history"))?;
        let record = Record {
            id: changeset.id.clone(),
            files: applied.to_vec(),
        };
        let text = serde_json::to_string_pretty(&record).map_err(io::Error::other)?;
        atomic_write(&self.record_path(&changeset.id), text.as_bytes())?;
        let outcome = if validated {
            Outcome::Validated
        } else {
            Outcome::Applied
        };
        self.push(changeset, outcome, Some(true))
    }

    /// Records a change set that validation rejected (and that was rolled back).
    pub fn record_rejected(&self, changeset: &ChangeSet, reason: &str) -> io::Result<()> {
        self.push(
            changeset,
            Outcome::RolledBack {
                reason: reason.into(),
            },
            Some(false),
        )
    }

    fn push(&self, changeset: &ChangeSet, outcome: Outcome, stat: Option<bool>) -> io::Result<()> {
        let mut history = self.load()?;
        if let Some(validated) = stat {
            history
                .rule_stats
                .entry(changeset.rule_id.clone())
                .or_default()
                .record(validated);
        }
        history.entries.push(HistoryEntry {
            id: changeset.id.clone(),
            rule_id: changeset.rule_id.clone(),
            description: changeset.description.clone(),
            timestamp: now(),
            outcome,
            files: changeset.paths().map(Path::to_path_buf).collect(),
        });
        self.save(&history)
    }

    /// Builds the change set that reverts `id`. Applying it fails with a conflict if any
    /// file changed after `id` was applied.
    pub fn undo_changeset(&self, id: &str) -> io::Result<ChangeSet> {
        let history = self.load()?;
        let latest = history
            .entries
            .iter()
            .rev()
            .find(|entry| entry.id == id)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, format!("unknown change set: {id}"))
            })?;
        if !matches!(latest.outcome, Outcome::Applied | Outcome::Validated) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("change set {id} is not currently applied"),
            ));
        }
        let text = fs::read_to_string(self.record_path(id))?;
        let record: Record = serde_json::from_str(&text)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let changes = record
            .files
            .iter()
            .rev()
            .map(|file| match (&file.before, &file.after) {
                (Some(before), Some(after)) => FileChange::Edit(Patch::from_source(
                    file.path.clone(),
                    after,
                    before.clone(),
                    format!("undo {id}"),
                )),
                (None, Some(after)) => FileChange::Delete {
                    path: file.path.clone(),
                    expected_source_hash: source_hash(after.as_bytes()),
                },
                (Some(before), None) => FileChange::Create {
                    path: file.path.clone(),
                    contents: before.clone(),
                },
                (None, None) => unreachable!("a change set never records a no-op file"),
            })
            .collect();
        Ok(ChangeSet::new(
            "PYLA-UNDO",
            format!("undo {id}: {}", latest.description),
            changes,
        ))
    }

    /// Marks `id` as reverted. Call after the undo change set was applied.
    pub fn mark_undone(&self, id: &str) -> io::Result<()> {
        let mut history = self.load()?;
        let entry = history
            .entries
            .iter()
            .rev()
            .find(|entry| entry.id == id)
            .cloned()
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, format!("unknown change set: {id}"))
            })?;
        history.entries.push(HistoryEntry {
            timestamp: now(),
            outcome: Outcome::Undone,
            ..entry
        });
        self.save(&history)
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_restores_exact_contents_and_detects_later_edits() {
        let dir = std::env::temp_dir().join(format!("pyla-history-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.py");
        fs::write(&a, "def f():\n    pass\n").unwrap();
        let set = ChangeSet::new(
            "T",
            "rename",
            vec![
                FileChange::Edit(Patch::from_source(
                    a.clone(),
                    "def f():\n    pass\n",
                    "def g():\n    pass\n".into(),
                    "t".into(),
                )),
                FileChange::Create {
                    path: dir.join("b.py"),
                    contents: "x = 1\n".into(),
                },
            ],
        );
        let store = HistoryStore::new(&dir);
        let applied = set.apply().unwrap();
        store.record_applied(&set, &applied, true).unwrap();
        assert_eq!(store.load().unwrap().rule_stats["T"].successes, 1);

        // A later edit blocks undo.
        fs::write(&a, "def g():\n    return 1\n").unwrap();
        assert!(store.undo_changeset(&set.id).unwrap().apply().is_err());
        fs::write(&a, "def g():\n    pass\n").unwrap();

        store.undo_changeset(&set.id).unwrap().apply().unwrap();
        store.mark_undone(&set.id).unwrap();
        assert_eq!(fs::read_to_string(&a).unwrap(), "def f():\n    pass\n");
        assert!(!dir.join("b.py").exists());
        assert!(store.undo_changeset(&set.id).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
