//! Deterministic, project-wide refactoring rules.
//!
//! Every rule turns parsed source files into one [`ChangeSet`], so a refactor touching
//! many files is previewable (`ChangeSet::diff`) and applied or rolled back as a unit.
//! Identifiers are found with a small per-language lexer that skips comments and
//! string literals; occurrences inside them are reported as warnings, never rewritten.

use crate::{ChangeSet, FileChange, Patch, Safety};
use pyla_ir::Program;
use serde::{Deserialize, Serialize};
use std::{fmt, ops::Range, path::PathBuf};

/// One parsed file handed to a refactoring rule.
#[derive(Debug, Clone)]
pub struct SourceFile {
    pub path: PathBuf,
    pub source: String,
    pub program: Program,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefactorPlan {
    pub changeset: ChangeSet,
    pub safety: Safety,
    /// Identifier occurrences rewritten.
    pub occurrences: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefactorError {
    InvalidName(String),
    NotFound(String),
    Ambiguous(String),
    Collision(String),
    Unsupported(String),
}

impl fmt::Display for RefactorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(detail) => write!(f, "invalid name: {detail}"),
            Self::NotFound(detail) => write!(f, "not found: {detail}"),
            Self::Ambiguous(detail) => write!(f, "ambiguous: {detail}"),
            Self::Collision(detail) => write!(f, "name collision: {detail}"),
            Self::Unsupported(detail) => write!(f, "unsupported: {detail}"),
        }
    }
}

impl std::error::Error for RefactorError {}

pub trait RefactorRule {
    fn rule_id(&self) -> &'static str;
    fn plan(&self, files: &[SourceFile]) -> Result<RefactorPlan, RefactorError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lang {
    Rust,
    Cpp,
    Python,
}

impl Lang {
    fn of(language: &str) -> Option<Self> {
        match language {
            "Rust" => Some(Self::Rust),
            "C++" => Some(Self::Cpp),
            "Python" => Some(Self::Python),
            _ => None,
        }
    }

    fn keywords(self) -> &'static [&'static str] {
        match self {
            Self::Rust => &[
                "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else",
                "enum", "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match",
                "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static", "struct",
                "super", "trait", "true", "type", "unsafe", "use", "where", "while",
            ],
            Self::Cpp => &[
                "auto",
                "bool",
                "break",
                "case",
                "catch",
                "char",
                "class",
                "const",
                "continue",
                "default",
                "delete",
                "do",
                "double",
                "else",
                "enum",
                "explicit",
                "extern",
                "false",
                "float",
                "for",
                "friend",
                "goto",
                "if",
                "inline",
                "int",
                "long",
                "namespace",
                "new",
                "nullptr",
                "operator",
                "private",
                "protected",
                "public",
                "return",
                "short",
                "signed",
                "sizeof",
                "static",
                "struct",
                "switch",
                "template",
                "this",
                "throw",
                "true",
                "try",
                "typedef",
                "typename",
                "union",
                "unsigned",
                "using",
                "virtual",
                "void",
                "volatile",
                "while",
            ],
            Self::Python => &[
                "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class",
                "continue", "def", "del", "elif", "else", "except", "finally", "for", "from",
                "global", "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass",
                "raise", "return", "try", "while", "with", "yield",
            ],
        }
    }
}

/// Byte ranges of identifiers in code, and of comments/strings that were skipped.
struct Scan {
    identifiers: Vec<Range<usize>>,
    skipped: Vec<Range<usize>>,
}

impl Scan {
    fn in_code(&self, position: usize) -> bool {
        !self
            .skipped
            .iter()
            .any(|range| range.start <= position && position < range.end)
    }
}

fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

fn is_ident_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

fn find_from(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || from > bytes.len() {
        return None;
    }
    bytes[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| from + offset)
}

/// End (exclusive) of a quoted literal opened at `start` with `quote`, honoring escapes.
fn skip_quoted(bytes: &[u8], start: usize, quote: u8, escapes: bool) -> usize {
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' if escapes => index += 2,
            byte if byte == quote => return index + 1,
            _ => index += 1,
        }
    }
    bytes.len()
}

fn is_string_prefix(lang: Lang, ident: &[u8]) -> bool {
    let lower = ident.to_ascii_lowercase();
    match lang {
        Lang::Rust => matches!(ident, b"b" | b"r" | b"br" | b"c" | b"cr"),
        Lang::Cpp => matches!(
            ident,
            b"R" | b"u8" | b"u" | b"U" | b"L" | b"u8R" | b"uR" | b"UR" | b"LR"
        ),
        Lang::Python => matches!(
            lower.as_slice(),
            b"r" | b"b" | b"u" | b"f" | b"rb" | b"br" | b"fr" | b"rf"
        ),
    }
}

/// Parses a string literal whose prefix is `bytes[start..quote_at]`; returns its end.
fn skip_prefixed_string(lang: Lang, bytes: &[u8], start: usize, quote_at: usize) -> usize {
    let prefix = &bytes[start..quote_at];
    match lang {
        Lang::Rust if prefix.ends_with(b"r") => {
            // r"..." or r#"..."#: count hashes, then find `"` followed by as many hashes.
            let mut index = quote_at;
            let mut hashes = 0;
            while bytes.get(index) == Some(&b'#') {
                hashes += 1;
                index += 1;
            }
            if bytes.get(index) != Some(&b'"') {
                return quote_at;
            }
            let mut closing = vec![b'"'];
            closing.extend(std::iter::repeat_n(b'#', hashes));
            find_from(bytes, index + 1, &closing).map_or(bytes.len(), |end| end + closing.len())
        }
        Lang::Cpp if prefix.ends_with(b"R") => {
            // R"delim( ... )delim"
            let Some(open) = find_from(bytes, quote_at + 1, b"(") else {
                return bytes.len();
            };
            let mut closing = vec![b')'];
            closing.extend_from_slice(&bytes[quote_at + 1..open]);
            closing.push(b'"');
            find_from(bytes, open + 1, &closing).map_or(bytes.len(), |end| end + closing.len())
        }
        Lang::Python => skip_python_string(bytes, quote_at),
        _ => skip_quoted(bytes, quote_at, bytes[quote_at], true),
    }
}

fn skip_python_string(bytes: &[u8], at: usize) -> usize {
    let quote = bytes[at];
    let triple = [quote; 3];
    if bytes[at..].starts_with(&triple) {
        let mut index = at + 3;
        while index < bytes.len() {
            if bytes[index] == b'\\' {
                index += 2;
            } else if bytes[index..].starts_with(&triple) {
                return index + 3;
            } else {
                index += 1;
            }
        }
        return bytes.len();
    }
    skip_quoted(bytes, at, quote, true)
}

fn scan(source: &str, lang: Lang) -> Scan {
    let bytes = source.as_bytes();
    let mut identifiers = Vec::new();
    let mut skipped = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        let next = bytes.get(index + 1).copied();
        // Comments.
        let line_comment = match lang {
            Lang::Python => byte == b'#',
            _ => byte == b'/' && next == Some(b'/'),
        };
        if line_comment {
            let end = find_from(bytes, index, b"\n").unwrap_or(bytes.len());
            skipped.push(index..end);
            index = end;
            continue;
        }
        if lang != Lang::Python && byte == b'/' && next == Some(b'*') {
            let mut depth = 1;
            let mut cursor = index + 2;
            while cursor < bytes.len() && depth > 0 {
                if bytes[cursor..].starts_with(b"*/") {
                    depth -= 1;
                    cursor += 2;
                } else if lang == Lang::Rust && bytes[cursor..].starts_with(b"/*") {
                    depth += 1;
                    cursor += 2;
                } else {
                    cursor += 1;
                }
            }
            skipped.push(index..cursor);
            index = cursor;
            continue;
        }
        // C/C++ preprocessor includes: `<string>` is a path, not an identifier.
        if lang == Lang::Cpp && byte == b'#' {
            let line_end = find_from(bytes, index, b"\n").unwrap_or(bytes.len());
            let line = &source[index..line_end];
            if line
                .trim_start_matches('#')
                .trim_start()
                .starts_with("include")
            {
                skipped.push(index..line_end);
                index = line_end;
                continue;
            }
        }
        // Strings and character literals.
        if byte == b'"' || (byte == b'\'' && lang != Lang::Rust) {
            let end = match lang {
                Lang::Python => skip_python_string(bytes, index),
                _ => skip_quoted(bytes, index, byte, true),
            };
            skipped.push(index..end);
            index = end;
            continue;
        }
        if byte == b'\'' && lang == Lang::Rust {
            if next == Some(b'\\') {
                let end = skip_quoted(bytes, index, b'\'', true);
                skipped.push(index..end);
                index = end;
                continue;
            }
            let char_len = next.map_or(1, |lead| match lead {
                0x00..=0x7f => 1,
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                _ => 4,
            });
            if bytes.get(index + 1 + char_len) == Some(&b'\'') {
                skipped.push(index..index + 2 + char_len);
                index += 2 + char_len;
            } else {
                // Lifetime or label: skip the tick and its name.
                index += 1;
                while index < bytes.len() && is_ident_continue(bytes[index]) {
                    index += 1;
                }
            }
            continue;
        }
        if is_ident_start(byte) {
            let start = index;
            while index < bytes.len() && is_ident_continue(bytes[index]) {
                index += 1;
            }
            let quote = bytes.get(index).copied();
            let rust_raw =
                lang == Lang::Rust && quote == Some(b'#') && bytes[start..index].ends_with(b"r");
            if (quote == Some(b'"') || quote == Some(b'\'') && lang == Lang::Python || rust_raw)
                && is_string_prefix(lang, &bytes[start..index])
            {
                let end = skip_prefixed_string(lang, bytes, start, index);
                if end > index {
                    skipped.push(start..end);
                    index = end;
                    continue;
                }
            }
            identifiers.push(start..index);
            continue;
        }
        if byte.is_ascii_digit() {
            while index < bytes.len()
                && (is_ident_continue(bytes[index])
                    || bytes[index] == b'.' && bytes.get(index + 1).is_some_and(u8::is_ascii_digit))
            {
                index += 1;
            }
            continue;
        }
        index += 1;
    }
    Scan {
        identifiers,
        skipped,
    }
}

fn line_of(source: &str, offset: usize) -> usize {
    source[..offset].matches('\n').count() + 1
}

fn validate_identifier(name: &str, lang: Lang) -> Result<(), RefactorError> {
    let bytes = name.as_bytes();
    let valid = !bytes.is_empty()
        && is_ident_start(bytes[0])
        && bytes.iter().all(|byte| is_ident_continue(*byte));
    if !valid {
        return Err(RefactorError::InvalidName(format!(
            "`{name}` is not a valid identifier"
        )));
    }
    if lang.keywords().contains(&name) {
        return Err(RefactorError::InvalidName(format!("`{name}` is a keyword")));
    }
    Ok(())
}

/// Counts whole-word occurrences of `name` inside skipped (comment/string) ranges.
fn skipped_mentions(source: &str, scan: &Scan, name: &str) -> usize {
    scan.skipped
        .iter()
        .map(|range| {
            let text = &source[range.clone()];
            let bytes = text.as_bytes();
            text.match_indices(name)
                .filter(|(at, _)| {
                    let before = at.checked_sub(1).map(|i| bytes[i]);
                    let after = bytes.get(at + name.len()).copied();
                    !before.is_some_and(is_ident_continue) && !after.is_some_and(is_ident_continue)
                })
                .count()
        })
        .sum()
}

/// Renames a function (and every identifier occurrence of it) across all files of
/// one language.
#[derive(Debug, Clone)]
pub struct RenameSymbol {
    pub from: String,
    pub to: String,
    /// Restricts the rename to one language (`Rust`, `C++`, `Python`).
    pub language: Option<String>,
}

impl RefactorRule for RenameSymbol {
    fn rule_id(&self) -> &'static str {
        "PYLA-REFACTOR-RENAME"
    }

    fn plan(&self, files: &[SourceFile]) -> Result<RefactorPlan, RefactorError> {
        if self.from == self.to {
            return Err(RefactorError::InvalidName(
                "old and new names are identical".into(),
            ));
        }
        let defined_in: Vec<&str> = files
            .iter()
            .filter(|file| {
                self.language
                    .as_deref()
                    .is_none_or(|language| file.program.language.eq_ignore_ascii_case(language))
            })
            .filter(|file| {
                file.program
                    .functions()
                    .any(|function| function.name == self.from)
            })
            .map(|file| file.program.language.as_str())
            .collect();
        let mut languages = defined_in.clone();
        languages.sort_unstable();
        languages.dedup();
        let language = match languages.as_slice() {
            [] => {
                return Err(RefactorError::NotFound(format!(
                    "no function named `{}`",
                    self.from
                )))
            }
            [one] => one.to_string(),
            many => {
                return Err(RefactorError::Ambiguous(format!(
                    "`{}` is defined in {}; pass --language",
                    self.from,
                    many.join(", ")
                )))
            }
        };
        let lang = Lang::of(&language)
            .ok_or_else(|| RefactorError::Unsupported(format!("language {language}")))?;
        validate_identifier(&self.to, lang)?;

        let scoped: Vec<(&SourceFile, Scan)> = files
            .iter()
            .filter(|file| file.program.language == language)
            .map(|file| (file, scan(&file.source, lang)))
            .collect();

        // Refuse if the new name is already used anywhere in scope: it could shadow or
        // be shadowed, which changes behavior.
        for (file, scan) in &scoped {
            if let Some(range) = scan
                .identifiers
                .iter()
                .find(|range| file.source[(*range).clone()] == *self.to)
            {
                return Err(RefactorError::Collision(format!(
                    "`{}` already used at {}:{}",
                    self.to,
                    file.path.display(),
                    line_of(&file.source, range.start)
                )));
            }
        }

        let mut changes = Vec::new();
        let mut occurrences = 0;
        let mut warnings = Vec::new();
        for (file, scan) in &scoped {
            let hits: Vec<&Range<usize>> = scan
                .identifiers
                .iter()
                .filter(|range| file.source[(*range).clone()] == *self.from)
                .collect();
            let mentions = skipped_mentions(&file.source, scan, &self.from);
            if mentions > 0 {
                warnings.push(format!(
                    "{}: {mentions} mention(s) of `{}` in comments or strings left unchanged",
                    file.path.display(),
                    self.from
                ));
            }
            if hits.is_empty() {
                continue;
            }
            occurrences += hits.len();
            let mut updated = String::with_capacity(file.source.len());
            let mut last = 0;
            for range in hits {
                updated.push_str(&file.source[last..range.start]);
                updated.push_str(&self.to);
                last = range.end;
            }
            updated.push_str(&file.source[last..]);
            changes.push(FileChange::Edit(Patch::from_source(
                file.path.clone(),
                &file.source,
                updated,
                format!("rename `{}` to `{}`", self.from, self.to),
            )));
        }
        if lang == Lang::Python {
            warnings.push(
                "Python: dynamic access (getattr, __all__ strings, f-strings) is not rewritten"
                    .into(),
            );
        }
        Ok(RefactorPlan {
            changeset: ChangeSet::new(
                self.rule_id(),
                format!("rename `{}` to `{}` ({language})", self.from, self.to),
                changes,
            ),
            safety: Safety::Validated,
            occurrences,
            warnings,
        })
    }
}

/// Moves one function definition (with its doc comments, attributes or decorators)
/// from one file to another of the same language.
#[derive(Debug, Clone)]
pub struct MoveFunction {
    pub name: String,
    pub from_file: PathBuf,
    pub to_file: PathBuf,
}

impl RefactorRule for MoveFunction {
    fn rule_id(&self) -> &'static str {
        "PYLA-REFACTOR-MOVE"
    }

    fn plan(&self, files: &[SourceFile]) -> Result<RefactorPlan, RefactorError> {
        let source_file = files
            .iter()
            .find(|file| file.path == self.from_file)
            .ok_or_else(|| {
                RefactorError::NotFound(format!("source file {}", self.from_file.display()))
            })?;
        let lang = Lang::of(&source_file.program.language).ok_or_else(|| {
            RefactorError::Unsupported(format!("language {}", source_file.program.language))
        })?;
        let matches: Vec<_> = source_file
            .program
            .functions()
            .filter(|function| function.name == self.name)
            .collect();
        let function = match matches.as_slice() {
            [] => {
                return Err(RefactorError::NotFound(format!(
                    "function `{}` in {}",
                    self.name,
                    self.from_file.display()
                )))
            }
            [one] => *one,
            _ => {
                return Err(RefactorError::Ambiguous(format!(
                    "`{}` is defined more than once in {} (overloads or methods)",
                    self.name,
                    self.from_file.display()
                )))
            }
        };
        let target = files.iter().find(|file| file.path == self.to_file);
        if let Some(target) = target {
            if target.program.language != source_file.program.language {
                return Err(RefactorError::Unsupported(
                    "move-function needs both files in the same language".into(),
                ));
            }
            if target.program.functions().any(|f| f.name == self.name) {
                return Err(RefactorError::Collision(format!(
                    "`{}` already defined in {}",
                    self.name,
                    self.to_file.display()
                )));
            }
        }
        let range = function_extent(&source_file.source, lang, function.location.start)
            .ok_or_else(|| {
                RefactorError::Unsupported(format!(
                    "could not find the body of `{}` (multi-line or macro-generated?)",
                    self.name
                ))
            })?;
        let text = source_file.source[range.clone()].to_string();
        let mut remaining = String::new();
        remaining.push_str(&source_file.source[..range.start]);
        remaining.push_str(source_file.source[range.end..].trim_start_matches('\n'));
        let description = format!(
            "move `{}` from {} to {}",
            self.name,
            self.from_file.display(),
            self.to_file.display()
        );
        let mut changes = vec![FileChange::Edit(Patch::from_source(
            source_file.path.clone(),
            &source_file.source,
            remaining,
            description.clone(),
        ))];
        let block = dedent(&text);
        match target {
            Some(target) => {
                let mut updated = target.source.clone();
                if !updated.is_empty() && !updated.ends_with('\n') {
                    updated.push('\n');
                }
                if !updated.is_empty() {
                    updated.push('\n');
                }
                updated.push_str(&block);
                changes.push(FileChange::Edit(Patch::from_source(
                    target.path.clone(),
                    &target.source,
                    updated,
                    description.clone(),
                )));
            }
            None => changes.push(FileChange::Create {
                path: self.to_file.clone(),
                contents: block,
            }),
        }
        Ok(RefactorPlan {
            changeset: ChangeSet::new(self.rule_id(), description, changes),
            safety: Safety::RequiresApproval,
            occurrences: 1,
            warnings: vec![
                "imports, `use`/`#include` lines and call-site paths are not updated; review and validate before keeping".into(),
            ],
        })
    }
}

fn dedent(text: &str) -> String {
    let indent = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start().len())
        .min()
        .unwrap_or(0);
    let mut out: String = text
        .trim_end()
        .lines()
        .map(|line| line.get(indent..).unwrap_or(line.trim_start()))
        .collect::<Vec<_>>()
        .join("\n");
    out.push('\n');
    out
}

fn line_offsets(source: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(source.match_indices('\n').map(|(at, _)| at + 1))
        .collect()
}

/// Byte range of the function whose signature starts on 1-based `line`, including
/// directly preceding doc comments, attributes and decorators, and its line break.
fn function_extent(source: &str, lang: Lang, line: usize) -> Option<Range<usize>> {
    let offsets = line_offsets(source);
    let line_index = line.checked_sub(1)?;
    let signature_start = *offsets.get(line_index)?;

    // Pull in leading attributes / doc comments / decorators.
    let mut first_line = line_index;
    while first_line > 0 {
        let previous = source[offsets[first_line - 1]..offsets[first_line]].trim();
        let attached = match lang {
            Lang::Rust => previous.starts_with("#[") || previous.starts_with("///"),
            Lang::Cpp => previous.starts_with("///") || previous.starts_with("template"),
            Lang::Python => previous.starts_with('@'),
        };
        if !attached {
            break;
        }
        first_line -= 1;
    }
    let start = offsets[first_line];

    let scan = scan(source, lang);
    let bytes = source.as_bytes();
    let end = match lang {
        Lang::Rust | Lang::Cpp => {
            let mut depth = 0usize;
            let mut index = signature_start;
            let mut end = None;
            while index < bytes.len() {
                if scan.in_code(index) {
                    match bytes[index] {
                        b';' if depth == 0 => return None, // declaration only
                        b'{' => depth += 1,
                        b'}' => {
                            depth = depth.checked_sub(1)?;
                            if depth == 0 {
                                end = Some(index + 1);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                index += 1;
            }
            end?
        }
        Lang::Python => {
            let indent_of = |text: &str| text.len() - text.trim_start().len();
            let def_line =
                &source[signature_start..*offsets.get(line_index + 1).unwrap_or(&source.len())];
            let base = indent_of(def_line);
            // Skip the (possibly multi-line) header until brackets balance.
            let mut depth = 0i32;
            let mut index = signature_start;
            while index < bytes.len() {
                if scan.in_code(index) {
                    match bytes[index] {
                        b'(' | b'[' | b'{' => depth += 1,
                        b')' | b']' | b'}' => depth -= 1,
                        b'\n' if depth <= 0 => break,
                        _ => {}
                    }
                }
                index += 1;
            }
            let mut end = (index + 1).min(bytes.len());
            let mut cursor = end;
            while cursor < bytes.len() {
                let line_end = find_from(bytes, cursor, b"\n").map_or(bytes.len(), |at| at + 1);
                let text = &source[cursor..line_end];
                if text.trim().is_empty() || !scan.in_code(cursor) {
                    cursor = line_end;
                    continue;
                }
                if indent_of(text) <= base {
                    break;
                }
                end = line_end;
                cursor = line_end;
            }
            end
        }
    };
    // Include the trailing newline so no blank gap is left behind.
    let end = if bytes.get(end) == Some(&b'\n') {
        end + 1
    } else {
        end
    };
    Some(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyla_ir::{Function, NodeKind, SourceLocation, TypeKind};

    fn file(path: &str, language: &str, source: &str, functions: &[(&str, usize)]) -> SourceFile {
        let mut program = Program::new(language, PathBuf::from(path), source.len());
        for (name, line) in functions {
            program.nodes.push(NodeKind::Function(Function {
                name: (*name).into(),
                owner: None,
                parameters: Vec::new(),
                return_type: TypeKind::Unknown,
                location: SourceLocation {
                    file: PathBuf::from(path),
                    start: *line,
                    end: *line,
                },
            }));
        }
        SourceFile {
            path: PathBuf::from(path),
            source: source.into(),
            program,
        }
    }

    fn after(plan: &RefactorPlan, path: &str) -> String {
        plan.changeset
            .changes
            .iter()
            .find_map(|change| match change {
                FileChange::Edit(patch) if patch.file.as_path() == std::path::Path::new(path) => {
                    Some(patch.replacement.clone())
                }
                FileChange::Create { path: p, contents } if p == &PathBuf::from(path) => {
                    Some(contents.clone())
                }
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn rename_skips_comments_strings_and_lookalikes() {
        let lib = file(
            "lib.rs",
            "Rust",
            "/// helper docs\nfn helper(x: u8) -> u8 { x }\nfn helper_two() {}\n",
            &[("helper", 2), ("helper_two", 3)],
        );
        let main = file(
            "main.rs",
            "Rust",
            "fn main() {\n    // call helper\n    let s = \"helper\";\n    let r = r#\"helper\"#;\n    let c = 'h';\n    helper(1);\n}\n",
            &[("main", 1)],
        );
        let plan = RenameSymbol {
            from: "helper".into(),
            to: "assist".into(),
            language: None,
        }
        .plan(&[lib, main])
        .unwrap();
        assert_eq!(plan.occurrences, 2);
        assert_eq!(
            after(&plan, "lib.rs"),
            "/// helper docs\nfn assist(x: u8) -> u8 { x }\nfn helper_two() {}\n"
        );
        assert!(after(&plan, "main.rs").contains("    assist(1);"));
        assert!(after(&plan, "main.rs").contains("\"helper\""));
        assert!(!plan.warnings.is_empty());
    }

    #[test]
    fn rename_rejects_collisions_keywords_and_ambiguity() {
        let py = file("a.py", "Python", "def f():\n    g = 1\n", &[("f", 1)]);
        let rename = |to: &str| RenameSymbol {
            from: "f".into(),
            to: to.into(),
            language: None,
        };
        assert!(matches!(
            rename("g").plan(std::slice::from_ref(&py)),
            Err(RefactorError::Collision(_))
        ));
        assert!(matches!(
            rename("class").plan(std::slice::from_ref(&py)),
            Err(RefactorError::InvalidName(_))
        ));
        let rs = file("a.rs", "Rust", "fn f() {}\n", &[("f", 1)]);
        assert!(matches!(
            rename("h").plan(&[py.clone(), rs.clone()]),
            Err(RefactorError::Ambiguous(_))
        ));
        let scoped = RenameSymbol {
            language: Some("python".into()),
            ..rename("h")
        };
        assert_eq!(scoped.plan(&[py, rs]).unwrap().changeset.changes.len(), 1);
    }

    #[test]
    fn python_strings_and_prefixes_are_skipped() {
        let source = "def f():\n    return f\"{f}\" + '''f''' + rb'f'\n\nx = f()\n";
        let plan = RenameSymbol {
            from: "f".into(),
            to: "g".into(),
            language: None,
        }
        .plan(&[file("m.py", "Python", source, &[("f", 1)])])
        .unwrap();
        assert_eq!(
            after(&plan, "m.py"),
            "def g():\n    return f\"{f}\" + '''f''' + rb'f'\n\nx = g()\n"
        );
    }

    #[test]
    fn move_python_function_with_decorator() {
        let source = "import os\n\n@cache\ndef slow(n):\n    if n:\n        return 1\n\n    return 2\n\n\ndef keep():\n    pass\n";
        let plan = MoveFunction {
            name: "slow".into(),
            from_file: "a.py".into(),
            to_file: "b.py".into(),
        }
        .plan(&[file("a.py", "Python", source, &[("slow", 4), ("keep", 11)])])
        .unwrap();
        assert_eq!(
            after(&plan, "b.py"),
            "@cache\ndef slow(n):\n    if n:\n        return 1\n\n    return 2\n"
        );
        assert_eq!(after(&plan, "a.py"), "import os\n\ndef keep():\n    pass\n");
    }

    #[test]
    fn move_cpp_function_respects_braces_in_strings() {
        let source = "int a() {\n    return 1;\n}\n\nint b() {\n    const char* s = \"}\";\n    return 2;\n}\n";
        let plan = MoveFunction {
            name: "b".into(),
            from_file: "x.cpp".into(),
            to_file: "y.cpp".into(),
        }
        .plan(&[
            file("x.cpp", "C++", source, &[("a", 1), ("b", 5)]),
            file("y.cpp", "C++", "int c() { return 3; }\n", &[("c", 1)]),
        ])
        .unwrap();
        assert_eq!(after(&plan, "x.cpp"), "int a() {\n    return 1;\n}\n\n");
        assert_eq!(
            after(&plan, "y.cpp"),
            "int c() { return 3; }\n\nint b() {\n    const char* s = \"}\";\n    return 2;\n}\n"
        );
    }
}
