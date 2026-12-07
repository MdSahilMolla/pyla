use clap::{Args, Parser, Subcommand, ValueEnum};
use pyla_core::{infer_language, Engine, Validation};
use pyla_transform::{
    refactor::{MoveFunction, RefactorPlan, RefactorRule, RenameSymbol},
    Safety,
};
use pyla_validate::Language;
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

#[derive(Debug, Parser)]
#[command(
    name = "pyla",
    version,
    about = "Deterministic code engineering platform"
)]
struct Cli {
    #[arg(long, global = true, help = "Emit machine-readable JSON")]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    Analyze(PathCommand),
    /// Plan a migration, or generate a typed project skeleton with --output
    Migrate {
        path: PathBuf,
        #[arg(long, default_value = "rust")]
        to: String,
        /// Directory to write the migrated project into (must be outside the source tree)
        #[arg(long)]
        output: Option<PathBuf>,
        /// With --output: list the files that would be created and write nothing
        #[arg(long, requires = "output")]
        dry_run: bool,
    },
    /// Project-wide refactorings applied as one atomic, validated, undoable change
    Refactor {
        #[command(subcommand)]
        command: RefactorCommand,
    },
    /// Show applied, rejected and undone change sets and per-rule statistics
    History {
        /// Project whose `.pyla/history.json` to read
        #[arg(long, default_value = ".")]
        project: PathBuf,
    },
    /// Revert a recorded change set (refuses if its files changed since)
    Undo {
        id: String,
        #[arg(long, default_value = ".")]
        project: PathBuf,
    },
    Validate {
        path: PathBuf,
        #[arg(long, value_enum, default_value_t = LanguageArg::Rust)]
        language: LanguageArg,
    },
    Optimize(PathCommand),
    Compare(PathCommand),
    Worktree {
        #[command(subcommand)]
        command: WorktreeCommand,
    },
}

#[derive(Debug, Subcommand)]
enum RefactorCommand {
    /// Rename a function and every reference to it across the project
    Rename {
        from: String,
        to: String,
        /// Project root to scan
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Restrict to one language when the name exists in several
        #[arg(long, value_enum)]
        language: Option<LanguageArg>,
        #[command(flatten)]
        apply: ApplyArgs,
    },
    /// Move a function definition to another file of the same language
    Move {
        name: String,
        from_file: PathBuf,
        to_file: PathBuf,
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Required to apply: moves do not update imports or call-site paths
        #[arg(long)]
        approve: bool,
        #[command(flatten)]
        apply: ApplyArgs,
    },
}

#[derive(Debug, Args)]
struct ApplyArgs {
    /// Print the diff and warnings; change nothing
    #[arg(long)]
    dry_run: bool,
    /// Toolchain to validate with (default: inferred from the changed files)
    #[arg(long, value_enum)]
    validate: Option<LanguageArg>,
    /// Keep the change without running a toolchain
    #[arg(long, conflicts_with = "validate")]
    no_validate: bool,
    /// Apply in a new git worktree at this path instead of the working tree
    #[arg(long, requires = "branch")]
    worktree: Option<PathBuf>,
    /// Branch to create for --worktree
    #[arg(long, requires = "worktree")]
    branch: Option<String>,
}

#[derive(Debug, Args)]
struct PathCommand {
    path: PathBuf,
}

#[derive(Debug, Subcommand)]
enum WorktreeCommand {
    Create {
        repository: PathBuf,
        path: PathBuf,
        branch: String,
    },
    Status {
        repository: PathBuf,
        path: PathBuf,
    },
    Remove {
        repository: PathBuf,
        path: PathBuf,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum LanguageArg {
    Rust,
    Python,
    Cpp,
}

impl From<LanguageArg> for Language {
    fn from(value: LanguageArg) -> Self {
        match value {
            LanguageArg::Rust => Self::Rust,
            LanguageArg::Python => Self::Python,
            LanguageArg::Cpp => Self::Cpp,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.json;
    match cli.command {
        Command::Analyze(command) => run_analyze(&command.path, json),
        Command::Migrate {
            path,
            to,
            output,
            dry_run,
        } => run_migrate(&path, &to, output.as_deref(), dry_run, json),
        Command::Refactor { command } => run_refactor(command, json),
        Command::History { project } => run_history(&project, json),
        Command::Undo { id, project } => run_undo(&id, &project, json),
        Command::Validate { path, language } => run_validate(&path, language.into(), json),
        Command::Optimize(command) => run_optimize(&command.path, json),
        Command::Compare(command) => run_compare(&command.path, json),
        Command::Worktree { command } => run_worktree(command, json),
    }
}

fn run_worktree(command: WorktreeCommand, json: bool) -> ExitCode {
    let engine = Engine::default();
    let result = match command {
        WorktreeCommand::Create {
            repository,
            path,
            branch,
        } => engine
            .create_worktree(&repository, &path, &branch)
            .map(|worktree| serde_json::json!({"path": worktree.path, "branch": worktree.branch})),
        WorktreeCommand::Status { repository, path } => pyla_transform::Worktree {
            repository,
            path,
            branch: String::new(),
        }
        .status()
        .map(|status| serde_json::json!({"status": status})),
        WorktreeCommand::Remove { repository, path } => pyla_transform::Worktree {
            repository,
            path,
            branch: String::new(),
        }
        .remove()
        .map(|_| serde_json::json!({"removed": true})),
    };
    match result {
        Ok(value) if json => print_json(&value, false),
        Ok(value) => {
            println!("{}", value);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("pyla: {error}");
            ExitCode::from(1)
        }
    }
}

fn run_optimize(path: &Path, json: bool) -> ExitCode {
    let source = match std::fs::read_to_string(path) {
        Ok(source) => source,
        Err(error) => {
            eprintln!("pyla: {error}");
            return ExitCode::from(1);
        }
    };
    let module = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("pyla_optimized");
    let candidates = Engine::default().optimization_candidates(&source, module);
    if json {
        return print_json(&candidates, false);
    }
    if candidates.is_empty() {
        println!("No deterministic optimization candidates found.");
    }
    for candidate in candidates {
        println!(
            "{}: {} ({})\n{}",
            candidate.rule_id, candidate.function, candidate.reason, candidate.generated_module
        );
    }
    ExitCode::SUCCESS
}

fn run_compare(path: &Path, json: bool) -> ExitCode {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) => {
            eprintln!("pyla: {error}");
            return ExitCode::from(1);
        }
    };
    let cases = match serde_json::from_str(&contents) {
        Ok(cases) => cases,
        Err(error) => {
            eprintln!("pyla: invalid comparison JSON: {error}");
            return ExitCode::from(1);
        }
    };
    let report = Engine::default().compare_outputs(cases);
    if json {
        return print_json(&report, !report.passed);
    }
    println!(
        "Differential verification: {}",
        if report.passed { "passed" } else { "failed" }
    );
    if report.passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn run_validate(path: &Path, language: Language, json: bool) -> ExitCode {
    let result = Engine::default().validate(path, language);
    if json {
        return print_json(&result, result.passed == Some(false));
    }
    println!(
        "Tool: {}\nAvailable: {}\nPassed: {}\n{}",
        result.tool,
        result.available,
        result
            .passed
            .map_or("not run", |passed| if passed { "yes" } else { "no" }),
        result.detail
    );
    if result.passed == Some(false) {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn fail(error: impl std::fmt::Display) -> ExitCode {
    eprintln!("pyla: {error}");
    ExitCode::from(1)
}

fn run_refactor(command: RefactorCommand, json: bool) -> ExitCode {
    let (rule, path, apply, approved): (Box<dyn RefactorRule>, PathBuf, ApplyArgs, bool) =
        match command {
            RefactorCommand::Rename {
                from,
                to,
                path,
                language,
                apply,
            } => (
                Box::new(RenameSymbol {
                    from,
                    to,
                    language: language.map(|language| {
                        match language {
                            LanguageArg::Rust => "Rust",
                            LanguageArg::Python => "Python",
                            LanguageArg::Cpp => "C++",
                        }
                        .to_string()
                    }),
                }),
                path,
                apply,
                true,
            ),
            RefactorCommand::Move {
                name,
                from_file,
                to_file,
                path,
                approve,
                apply,
            } => {
                let absolute = |file: PathBuf| std::path::absolute(&file).unwrap_or(file);
                let canonical =
                    |file: PathBuf| file.canonicalize().unwrap_or_else(|_| absolute(file));
                let to_file = match to_file.parent().filter(|p| !p.as_os_str().is_empty()) {
                    Some(parent) => parent
                        .canonicalize()
                        .map(|dir| dir.join(to_file.file_name().unwrap_or_default()))
                        .unwrap_or_else(|_| absolute(to_file.clone())),
                    None => absolute(to_file),
                };
                (
                    Box::new(MoveFunction {
                        name,
                        from_file: canonical(from_file),
                        to_file,
                    }),
                    path,
                    apply,
                    approve,
                )
            }
        };
    let engine = Engine::default();
    let plan = match engine.plan_refactor(rule.as_ref(), &path) {
        Ok(plan) => plan,
        Err(error) => return fail(error),
    };
    if plan.changeset.is_empty() {
        return fail("nothing to change");
    }
    let diff = match plan.changeset.diff() {
        Ok(diff) => diff,
        Err(error) => return fail(error),
    };
    if apply.dry_run {
        return print_plan(&plan, &diff, json);
    }
    if plan.safety == Safety::RequiresApproval && !approved {
        print_plan(&plan, &diff, json);
        return fail("this refactor requires review; re-run with --approve to apply");
    }
    let validation = if apply.no_validate {
        Validation::Skip
    } else {
        match apply
            .validate
            .map(Language::from)
            .or_else(|| infer_language(&plan.changeset))
        {
            Some(language) => Validation::Required(language),
            None => return fail("cannot infer a toolchain; pass --validate or --no-validate"),
        }
    };
    let project = match path.canonicalize() {
        Ok(project) => project,
        Err(error) => return fail(error),
    };
    let result = match (&apply.worktree, &apply.branch) {
        (Some(worktree), Some(branch)) => {
            engine.apply_in_worktree(&plan.changeset, &project, worktree, branch, validation)
        }
        _ => engine.apply_changeset(&plan.changeset, &project, validation, &project),
    };
    match result {
        Ok(report) if json => print_json(&report, false),
        Ok(report) => {
            for warning in &plan.warnings {
                eprintln!("warning: {warning}");
            }
            println!(
                "Applied {} ({} occurrence(s) in {} file(s)): {}",
                report.changeset_id,
                plan.occurrences,
                report.files.len(),
                report.description
            );
            match (&report.validation, &report.worktree) {
                (Some(validation), _) => println!("Validated with {}.", validation.tool),
                (None, _) => println!("Validation skipped."),
            }
            if let Some(worktree) = &report.worktree {
                println!(
                    "Changes are in worktree {} on branch {}. Review, commit and merge there.",
                    worktree.path.display(),
                    worktree.branch
                );
            } else {
                println!(
                    "Undo with: pyla undo {} --project {}",
                    report.changeset_id,
                    project.display()
                );
            }
            ExitCode::SUCCESS
        }
        Err(error) => fail(error),
    }
}

fn print_plan(plan: &RefactorPlan, diff: &str, json: bool) -> ExitCode {
    if json {
        return print_json(
            &serde_json::json!({
                "changeset": plan.changeset,
                "safety": plan.safety,
                "occurrences": plan.occurrences,
                "warnings": plan.warnings,
                "diff": diff,
            }),
            false,
        );
    }
    print!("{diff}");
    for warning in &plan.warnings {
        eprintln!("warning: {warning}");
    }
    println!(
        "\n{}: {} occurrence(s) in {} file(s), safety {:?}. Dry run: no files changed.",
        plan.changeset.id,
        plan.occurrences,
        plan.changeset.changes.len(),
        plan.safety
    );
    ExitCode::SUCCESS
}

fn run_history(project: &Path, json: bool) -> ExitCode {
    let history = match Engine::default().history(project) {
        Ok(history) => history,
        Err(error) => return fail(error),
    };
    if json {
        return print_json(&history, false);
    }
    if history.entries.is_empty() {
        println!(
            "No change sets recorded in {}.",
            project.join(".pyla").display()
        );
    }
    for entry in &history.entries {
        println!(
            "{}  {:<22} {:?}  {} ({} file(s))",
            entry.id,
            entry.rule_id,
            entry.outcome,
            entry.description,
            entry.files.len()
        );
    }
    if !history.rule_stats.is_empty() {
        println!("\nRule statistics:");
        for (rule, stats) in &history.rule_stats {
            println!(
                "  {rule}: {} attempt(s), {} kept, {} rejected ({}% success)",
                stats.attempts,
                stats.successes,
                stats.failures,
                stats.success_rate_percent()
            );
        }
    }
    ExitCode::SUCCESS
}

fn run_undo(id: &str, project: &Path, json: bool) -> ExitCode {
    match Engine::default().undo(id, project) {
        Ok(report) if json => print_json(&report, false),
        Ok(report) => {
            println!("Reverted {id} ({} file(s)).", report.files.len());
            ExitCode::SUCCESS
        }
        Err(error) => fail(error),
    }
}

fn run_migrate(
    path: &Path,
    target: &str,
    output: Option<&Path>,
    dry_run: bool,
    json: bool,
) -> ExitCode {
    let engine = Engine::default();
    if let (Some(output), true) = (output, dry_run) {
        return match engine.migration_changeset(path, target, output) {
            Ok(changeset) => {
                if let Err(error) = changeset.preflight() {
                    return fail(error);
                }
                let files: Vec<_> = changeset.paths().map(Path::to_path_buf).collect();
                if json {
                    return print_json(
                        &serde_json::json!({"dry_run": true, "files": files}),
                        false,
                    );
                }
                for file in files {
                    println!("Would create {}", file.display());
                }
                println!("Dry run: no files written.");
                ExitCode::SUCCESS
            }
            Err(error) => fail(error),
        };
    }
    if let Some(output) = output {
        return match engine.generate_migration(path, target, output) {
            Ok(files) if json => print_json(&files, false),
            Ok(files) => {
                for file in files {
                    println!("Generated {}", file.display());
                }
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("pyla: {error}");
                ExitCode::from(1)
            }
        };
    }
    match engine.migration_plan(path, target) {
        Ok(plans) if json => print_json(&plans, false),
        Ok(plans) => {
            for plan in plans {
                println!("{plan}");
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("pyla: {error}");
            ExitCode::from(1)
        }
    }
}

fn run_analyze(path: &Path, json: bool) -> ExitCode {
    let report = match Engine::default().analyze(path) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("pyla: {error}");
            return ExitCode::from(1);
        }
    };
    if json {
        return print_json(&report, false);
    }
    println!(
        "PYLA Code Analysis\n------------------\n\nProject: {}\n\nLanguages detected:",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(".")
    );
    for (language, count) in &report.languages {
        println!("  {language}: {count} files");
    }
    println!("\nFiles analyzed: {}\n\nDiagnostics:\n  Errors:       {}\n  Warnings:     {}\n  Suggestions:  {}\n\nAnalysis completed.", report.files_analyzed, report.errors(), report.warnings(), report.suggestions());
    for diagnostic in &report.diagnostics {
        println!(
            "\n{}:{}: {} [{}]",
            diagnostic.location.file.display(),
            diagnostic.location.start,
            diagnostic.message,
            diagnostic.rule_id
        );
        if let Some(suggestion) = &diagnostic.suggestion {
            println!("  suggestion: {suggestion}");
        }
    }
    ExitCode::SUCCESS
}

fn print_json<T: serde::Serialize>(value: &T, failed: bool) -> ExitCode {
    match serde_json::to_string_pretty(value) {
        Ok(serialized) => {
            println!("{serialized}");
            if failed {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(error) => {
            eprintln!("pyla: cannot serialize JSON output: {error}");
            ExitCode::from(1)
        }
    }
}
