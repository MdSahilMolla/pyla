use pyla_frontend::{Diagnostic, Registry, Severity};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io, path::Path};

mod walk;
pub use walk::{walk_sources, DEFAULT_SKIPPED_DIRS};

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalysisReport {
    pub files_analyzed: usize,
    pub languages: BTreeMap<String, usize>,
    pub diagnostics: Vec<Diagnostic>,
}

impl AnalysisReport {
    pub fn errors(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count()
    }
    pub fn warnings(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .count()
    }
    pub fn suggestions(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Suggestion)
            .count()
    }
}

pub fn analyze_path(root: &Path, registry: &Registry) -> io::Result<AnalysisReport> {
    let mut report = AnalysisReport::default();
    for path in walk_sources(root)? {
        let Some(adapter) = registry.adapter_for(&path) else {
            continue;
        };
        let source = fs::read_to_string(&path)?;
        let program = adapter
            .parse(&source, &path)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        *report
            .languages
            .entry(adapter.language_id().to_string())
            .or_default() += 1;
        report.files_analyzed += 1;
        report
            .diagnostics
            .extend(adapter.analyze(&source, &program));
    }
    Ok(report)
}
