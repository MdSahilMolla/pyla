use pyla_analysis::{analyze_path, walk_sources, AnalysisReport};
use pyla_frontend::Registry;
use pyla_transform::{
    compare_outputs, detect_python_optimizations,
    history::{History, HistoryStore},
    migrate::{build_project, Target},
    refactor::{RefactorError, RefactorPlan, RefactorRule, SourceFile},
    ChangeSet, DifferentialReport, FileChange, MigrationPlan, OptimizationCandidate, Patch,
    PatchError, PatchTransaction, Worktree, WorktreeError,
};
use pyla_validate::{validate_project, Language, ValidationResult};
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Component, Path, PathBuf},
};

#[derive(Default)]
pub struct Engine {
    registry: Registry,
}

#[derive(Debug)]
pub enum ExecutionError {
    Patch(PatchError),
    ValidationUnavailable(String),
    ValidationFailed(String),
    Rollback(PatchError),
    Worktree(WorktreeError),
    Refactor(RefactorError),
    Io(io::Error),
    /// The changes were applied and kept, but could not be written to history.
    History(io::Error),
}

impl std::fmt::Display for ExecutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Patch(error) => write!(f, "patch failed: {error}"),
            Self::ValidationUnavailable(detail) => write!(f, "validation unavailable: {detail}"),
            Self::ValidationFailed(detail) => write!(f, "validation failed: {detail}"),
            Self::Rollback(error) => write!(f, "rollback failed: {error}"),
            Self::Worktree(error) => write!(f, "worktree: {error}"),
            Self::Refactor(error) => write!(f, "refactor: {error}"),
            Self::Io(error) => write!(f, "{error}"),
            Self::History(error) => write!(
                f,
                "changes applied, but history could not be recorded (undo unavailable): {error}"
            ),
        }
    }
}

impl std::error::Error for ExecutionError {}

impl From<io::Error> for ExecutionError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<RefactorError> for ExecutionError {
    fn from(error: RefactorError) -> Self {
        Self::Refactor(error)
    }
}

/// How a change set is checked before it is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Validation {
    /// Keep the change only if this toolchain validates the project. An unavailable
    /// toolchain counts as a failure.
    Required(Language),
    /// Keep the change without running a toolchain.
    Skip,
}

/// Result of applying a change set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyReport {
    pub changeset_id: String,
    pub description: String,
    pub files: Vec<PathBuf>,
    pub validation: Option<ValidationResult>,
    /// Set when the change was applied in an isolated worktree branch.
    pub worktree: Option<Worktree>,
}

impl Engine {
    pub fn analyze(&self, path: &Path) -> io::Result<AnalysisReport> {
        analyze_path(path, &self.registry)
    }

    /// Parses every supported, non-ignored source file under `path`. Paths are made
    /// absolute so change sets and history stay valid from any working directory.
    pub fn load_sources(&self, path: &Path) -> io::Result<Vec<SourceFile>> {
        let root = path.canonicalize()?;
        let mut files = Vec::new();
        for file in walk_sources(&root)? {
            let Some(adapter) = self.registry.adapter_for(&file) else {
                continue;
            };
            let source = std::fs::read_to_string(&file)?;
            let program = adapter
                .parse(&source, &file)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            files.push(SourceFile {
                path: file,
                source,
                program,
            });
        }
        Ok(files)
    }

    pub fn migration_plan(&self, path: &Path, target: &str) -> io::Result<Vec<MigrationPlan>> {
        if target.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "target language cannot be empty",
            ));
        }
        let mut plans = Vec::new();
        for file in walk_sources(path)? {
            let Some(adapter) = self.registry.adapter_for(&file) else {
                continue;
            };
            let source = std::fs::read_to_string(&file)?;
            let program = adapter
                .parse(&source, &file)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            plans.push(MigrationPlan::from_program(&program, target));
        }
        Ok(plans)
    }

    /// Plans a migration as one change set of file creations under `output`, without
    /// writing anything. Use [`ChangeSet::paths`] / [`ChangeSet::diff`] to preview.
    pub fn migration_changeset(
        &self,
        path: &Path,
        target: &str,
        output: &Path,
    ) -> io::Result<ChangeSet> {
        let parsed_target = Target::parse(target).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unsupported target language: {target}"),
            )
        })?;
        if resolve_path(output)?.starts_with(resolve_path(path)?) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "migration output must not be inside the source tree",
            ));
        }
        let plans = self.migration_plan(path, target)?;
        let source_root = if path.is_file() {
            path.parent().unwrap_or(Path::new(""))
        } else {
            path
        };
        let project_name = resolve_path(source_root)?
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "migrated".into());
        let changes = build_project(&plans, source_root, parsed_target, &project_name)
            .into_iter()
            .map(|(relative, contents)| FileChange::Create {
                path: output.join(relative),
                contents,
            })
            .collect();
        Ok(ChangeSet::new(
            "PYLA-MIGRATE-001",
            format!("migrate {} to {target}", path.display()),
            changes,
        ))
    }

    /// Writes the migrated project. All files are created or none are: an existing
    /// file at any destination aborts before anything is written.
    pub fn generate_migration(
        &self,
        path: &Path,
        target: &str,
        output: &Path,
    ) -> io::Result<Vec<PathBuf>> {
        let changeset = self.migration_changeset(path, target, output)?;
        changeset.apply().map_err(patch_to_io)?;
        Ok(changeset.paths().map(Path::to_path_buf).collect())
    }

    pub fn validate(&self, path: &Path, language: Language) -> ValidationResult {
        validate_project(path, language)
    }

    pub fn apply_patch(&self, patch: &Patch) -> Result<(), PatchError> {
        patch.apply()
    }

    pub fn optimization_candidates(
        &self,
        source: &str,
        module: &str,
    ) -> Vec<OptimizationCandidate> {
        detect_python_optimizations(source, module)
    }

    pub fn compare_outputs(&self, cases: Vec<(String, String, String)>) -> DifferentialReport {
        compare_outputs(cases)
    }

    /// Applies a candidate only while validation passes; otherwise restores the exact source.
    pub fn apply_patch_validated(
        &self,
        patch: &Patch,
        project: &Path,
        language: Language,
    ) -> Result<ValidationResult, ExecutionError> {
        let transaction = patch.begin_transaction().map_err(ExecutionError::Patch)?;
        let result = self.validate(project, language);
        match (result.available, result.passed) {
            (true, Some(true)) => {
                transaction.commit();
                Ok(result)
            }
            (false, _) => Self::rollback_patch(
                transaction,
                ExecutionError::ValidationUnavailable(result.detail),
            ),
            (_, _) => {
                Self::rollback_patch(transaction, ExecutionError::ValidationFailed(result.detail))
            }
        }
    }

    fn rollback_patch(
        transaction: PatchTransaction,
        error: ExecutionError,
    ) -> Result<ValidationResult, ExecutionError> {
        transaction.rollback().map_err(ExecutionError::Rollback)?;
        Err(error)
    }

    pub fn create_worktree(
        &self,
        repository: &Path,
        path: &Path,
        branch: &str,
    ) -> Result<Worktree, WorktreeError> {
        Worktree::create(repository, path, branch)
    }

    /// Runs a refactoring rule over every source file under `path`.
    pub fn plan_refactor(
        &self,
        rule: &dyn RefactorRule,
        path: &Path,
    ) -> Result<RefactorPlan, ExecutionError> {
        let files = self.load_sources(path)?;
        Ok(rule.plan(&files)?)
    }

    /// Applies `changeset` atomically, validates `project`, and keeps the change only
    /// if validation passes (or is skipped). Outcomes are recorded in
    /// `<history_root>/.pyla/history.json`.
    pub fn apply_changeset(
        &self,
        changeset: &ChangeSet,
        project: &Path,
        validation: Validation,
        history_root: &Path,
    ) -> Result<ApplyReport, ExecutionError> {
        let store = HistoryStore::new(history_root);
        let transaction = changeset.begin().map_err(ExecutionError::Patch)?;
        let result = match validation {
            Validation::Skip => None,
            Validation::Required(language) => {
                let result = self.validate(project, language);
                let failure = match (result.available, result.passed) {
                    (true, Some(true)) => None,
                    (false, _) => {
                        Some(ExecutionError::ValidationUnavailable(result.detail.clone()))
                    }
                    _ => Some(ExecutionError::ValidationFailed(result.detail.clone())),
                };
                if let Some(error) = failure {
                    transaction.rollback().map_err(ExecutionError::Rollback)?;
                    // Rejections only update statistics; nothing on disk changed.
                    let _ = store.record_rejected(changeset, &error.to_string());
                    return Err(error);
                }
                Some(result)
            }
        };
        let applied = transaction.commit();
        store
            .record_applied(changeset, &applied, result.is_some())
            .map_err(ExecutionError::History)?;
        Ok(ApplyReport {
            changeset_id: changeset.id.clone(),
            description: changeset.description.clone(),
            files: applied.into_iter().map(|file| file.path).collect(),
            validation: result,
            worktree: None,
        })
    }

    /// Replays `changeset` (planned against `repository`) inside a fresh git worktree on
    /// a new branch and validates it there. The main checkout is never modified. On
    /// success the worktree and branch are left for review; on failure both are removed.
    ///
    /// The worktree starts from `HEAD`, so files with uncommitted changes in the main
    /// checkout fail the hash check instead of being silently overwritten.
    pub fn apply_in_worktree(
        &self,
        changeset: &ChangeSet,
        repository: &Path,
        worktree_path: &Path,
        branch: &str,
        validation: Validation,
    ) -> Result<ApplyReport, ExecutionError> {
        let repository = repository.canonicalize()?;
        let worktree = Worktree::create(&repository, worktree_path, branch)
            .map_err(ExecutionError::Worktree)?;
        let worktree_root = worktree.path.canonicalize()?;
        let outcome = changeset
            .rebase(&repository, &worktree_root)
            .map_err(ExecutionError::Patch)
            .and_then(|rebased| {
                self.apply_changeset(&rebased, &worktree_root, validation, &repository)
            });
        match outcome {
            Ok(mut report) => {
                report.worktree = Some(worktree);
                Ok(report)
            }
            Err(error) => {
                worktree.discard().map_err(ExecutionError::Worktree)?;
                Err(error)
            }
        }
    }

    pub fn history(&self, history_root: &Path) -> io::Result<History> {
        HistoryStore::new(history_root).load()
    }

    /// Reverts a recorded change set. Refuses (with a conflict) if any of its files
    /// changed after it was applied.
    pub fn undo(&self, id: &str, history_root: &Path) -> Result<ApplyReport, ExecutionError> {
        let store = HistoryStore::new(history_root);
        let undo = store.undo_changeset(id)?;
        let applied = undo.apply().map_err(ExecutionError::Patch)?;
        store.mark_undone(id).map_err(ExecutionError::History)?;
        Ok(ApplyReport {
            changeset_id: undo.id.clone(),
            description: undo.description.clone(),
            files: applied.into_iter().map(|file| file.path).collect(),
            validation: None,
            worktree: None,
        })
    }
}

/// Toolchain implied by the files a change set touches, if they share one language.
pub fn infer_language(changeset: &ChangeSet) -> Option<Language> {
    let mut languages = changeset
        .paths()
        .filter_map(|path| match path.extension()?.to_str()? {
            "rs" => Some(Language::Rust),
            "py" | "pyw" => Some(Language::Python),
            "c" | "cc" | "cpp" | "cxx" | "h" | "hpp" => Some(Language::Cpp),
            _ => None,
        });
    let first = languages.next()?;
    languages.all(|language| language == first).then_some(first)
}

fn patch_to_io(error: PatchError) -> io::Error {
    let kind = match &error {
        PatchError::AlreadyExists { .. } => io::ErrorKind::AlreadyExists,
        PatchError::Conflict { .. } | PatchError::Duplicate { .. } => io::ErrorKind::InvalidData,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, error.to_string())
}

/// Resolves symlinks, `.` and `..` so paths can be compared reliably, even when
/// the trailing part of the path does not exist yet.
fn resolve_path(path: &Path) -> io::Result<PathBuf> {
    let mut resolved = PathBuf::new();
    for component in std::path::absolute(path)?.components() {
        match component {
            Component::ParentDir => {
                resolved.pop();
            }
            Component::CurDir => {}
            other => {
                resolved.push(other);
                if resolved.exists() {
                    resolved = resolved.canonicalize()?;
                }
            }
        }
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyla_transform::refactor::RenameSymbol;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pyla-core-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("main.rs"), "fn main() {}\n").unwrap();
        dir
    }

    #[test]
    fn migration_output_inside_source_is_rejected_even_via_dot_dot() {
        let source = scratch_dir("inside");
        let output = source.join("sub").join("..").join("out");
        let error = Engine::default()
            .generate_migration(&source, "Python", &output)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(!source.join("out").exists());
        std::fs::remove_dir_all(source).unwrap();
    }

    #[test]
    fn unsupported_target_creates_no_output_directory() {
        let source = scratch_dir("target");
        let output = source.with_extension("out");
        let error = Engine::default()
            .generate_migration(&source, "Cobol", &output)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(!output.exists());
        std::fs::remove_dir_all(source).unwrap();
    }

    #[test]
    fn migration_writes_project_outside_source_and_never_overwrites() {
        let source = scratch_dir("ok");
        let output = source.with_extension("out");
        let _ = std::fs::remove_dir_all(&output);
        let files = Engine::default()
            .generate_migration(&source, "Python", &output)
            .unwrap();
        let module = output.join(format!("pyla_core_ok_{}/main.py", std::process::id()));
        assert!(files.contains(&module), "{files:?}");
        assert!(std::fs::read_to_string(&module)
            .unwrap()
            .contains("def main() -> None:"));
        assert!(files.contains(&output.join("MIGRATION.md")));

        // A second run must not touch the existing output.
        std::fs::write(&module, "edited\n").unwrap();
        let error = Engine::default()
            .generate_migration(&source, "Python", &output)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&module).unwrap(), "edited\n");
        std::fs::remove_dir_all(source).unwrap();
        std::fs::remove_dir_all(output).unwrap();
    }

    #[test]
    fn refactor_apply_history_and_undo_round_trip() {
        let root = scratch_dir("refactor");
        std::fs::create_dir_all(root.join("pkg")).unwrap();
        std::fs::write(
            root.join("main.py"),
            "from pkg.util import area\n\nprint(area(2))\n",
        )
        .unwrap();
        std::fs::write(root.join("pkg/util.py"), "def area(r):\n    return r * r\n").unwrap();
        let originals = (
            std::fs::read_to_string(root.join("main.py")).unwrap(),
            std::fs::read_to_string(root.join("pkg/util.py")).unwrap(),
        );
        let engine = Engine::default();
        let plan = engine
            .plan_refactor(
                &RenameSymbol {
                    from: "area".into(),
                    to: "square".into(),
                    language: None,
                },
                &root,
            )
            .unwrap();
        assert_eq!(plan.occurrences, 3);
        assert!(plan.changeset.diff().unwrap().contains("+def square(r):"));

        let report = engine
            .apply_changeset(&plan.changeset, &root, Validation::Skip, &root)
            .unwrap();
        assert_eq!(report.files.len(), 2);
        assert!(std::fs::read_to_string(root.join("main.py"))
            .unwrap()
            .contains("print(square(2))"));
        let history = engine.history(&root).unwrap();
        assert_eq!(history.entries.len(), 1);
        assert_eq!(history.rule_stats["PYLA-REFACTOR-RENAME"].successes, 1);

        // The walker skips `.pyla/`, so history files never show up as sources.
        assert!(engine
            .load_sources(&root)
            .unwrap()
            .iter()
            .all(|file| !file.path.to_string_lossy().contains(".pyla")));

        engine.undo(&report.changeset_id, &root).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("main.py")).unwrap(),
            originals.0
        );
        assert_eq!(
            std::fs::read_to_string(root.join("pkg/util.py")).unwrap(),
            originals.1
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=pyla",
                "-c",
                "user.email=pyla@example.invalid",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            status.status.success(),
            "{}",
            String::from_utf8_lossy(&status.stderr)
        );
    }

    #[test]
    fn worktree_runs_never_touch_main_checkout() {
        let repo = scratch_dir("worktree-repo");
        std::fs::remove_file(repo.join("main.rs")).unwrap();
        std::fs::write(
            repo.join("calc.py"),
            "def area(r):\n    return r * r\n\nprint(area(3))\n",
        )
        .unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let engine = Engine::default();
        let rename = |to: &str| {
            engine
                .plan_refactor(
                    &RenameSymbol {
                        from: "area".into(),
                        to: to.into(),
                        language: None,
                    },
                    &repo,
                )
                .unwrap()
                .changeset
        };

        let worktree_path = repo.with_extension("wt-ok");
        let _ = std::fs::remove_dir_all(&worktree_path);
        let report = engine
            .apply_in_worktree(
                &rename("square"),
                &repo,
                &worktree_path,
                "pyla/rename-ok",
                Validation::Skip,
            )
            .unwrap();
        let worktree = report.worktree.clone().unwrap();
        assert!(std::fs::read_to_string(worktree_path.join("calc.py"))
            .unwrap()
            .contains("def square(r):"));
        assert!(std::fs::read_to_string(repo.join("calc.py"))
            .unwrap()
            .contains("def area(r):"));
        worktree.discard().unwrap();

        // A change that fails validation is discarded together with its worktree and branch.
        if pyla_validate::detect(Language::Python).available {
            let mut broken = rename("square");
            if let FileChange::Edit(patch) = &mut broken.changes[0] {
                patch.replacement.push_str("def broken(:\n");
            }
            let worktree_path = repo.with_extension("wt-bad");
            let _ = std::fs::remove_dir_all(&worktree_path);
            let error = engine
                .apply_in_worktree(
                    &broken,
                    &repo,
                    &worktree_path,
                    "pyla/rename-bad",
                    Validation::Required(Language::Python),
                )
                .unwrap_err();
            assert!(
                matches!(error, ExecutionError::ValidationFailed(_)),
                "{error}"
            );
            assert!(!worktree_path.exists());
            let branches = std::process::Command::new("git")
                .args(["branch", "--list", "pyla/*"])
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(String::from_utf8_lossy(&branches.stdout).trim().is_empty());
            let history = engine.history(&repo).unwrap();
            assert_eq!(history.rule_stats["PYLA-REFACTOR-RENAME"].failures, 1);
        }
        std::fs::remove_dir_all(repo).unwrap();
    }
}
