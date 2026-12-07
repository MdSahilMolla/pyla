//! Typed migration output: per-file target modules, a buildable project skeleton and
//! a `MIGRATION.md` checklist.
//!
//! Generated bodies are stubs (`todo!()`, `raise NotImplementedError`, `throw`), but the
//! output compiles/imports as-is: unknown source types map to an explicit placeholder
//! (`Unmapped`, `std::any`, or no annotation) and are listed in the checklist.

use crate::{MigrationPlan, SemanticFidelity};
use pyla_ir::{Function, Parameter, SourceLocation, TypeKind};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Rust,
    Python,
    Cpp,
}

impl Target {
    pub fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "rust" | "rs" => Some(Self::Rust),
            "python" | "py" => Some(Self::Python),
            "cpp" | "c++" | "c" => Some(Self::Cpp),
            _ => None,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Rust => "rs",
            Self::Python => "py",
            Self::Cpp => "cpp",
        }
    }

    fn display(self) -> &'static str {
        match self {
            Self::Rust => "Rust",
            Self::Python => "Python",
            Self::Cpp => "C++",
        }
    }

    fn keywords(self) -> &'static [&'static str] {
        match self {
            Self::Rust => &[
                "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else",
                "enum", "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match",
                "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static", "struct",
                "super", "trait", "true", "type", "unsafe", "use", "where", "while", "abstract",
                "become", "box", "do", "final", "macro", "override", "priv", "typeof", "unsized",
                "virtual", "yield", "try", "gen",
            ],
            Self::Python => &[
                "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class",
                "continue", "def", "del", "elif", "else", "except", "finally", "for", "from",
                "global", "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass",
                "raise", "return", "try", "while", "with", "yield",
            ],
            Self::Cpp => &[
                "alignas",
                "alignof",
                "and",
                "asm",
                "auto",
                "bool",
                "break",
                "case",
                "catch",
                "char",
                "class",
                "const",
                "constexpr",
                "continue",
                "default",
                "delete",
                "do",
                "double",
                "else",
                "enum",
                "explicit",
                "export",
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
                "mutable",
                "namespace",
                "new",
                "noexcept",
                "not",
                "nullptr",
                "operator",
                "or",
                "private",
                "protected",
                "public",
                "register",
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
                "xor",
            ],
        }
    }
}

/// Makes `name` a valid, non-keyword identifier in `target`.
pub fn sanitize_ident(name: &str, target: Target) -> String {
    let mut ident: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if ident.is_empty() || ident.starts_with(|c: char| c.is_ascii_digit()) {
        ident.insert(0, '_');
    }
    if target.keywords().contains(&ident.as_str()) {
        match (target, ident.as_str()) {
            (Target::Rust, "self" | "Self" | "super" | "crate") => ident.push('_'),
            (Target::Rust, _) => ident.insert_str(0, "r#"),
            _ => ident.push('_'),
        }
    }
    ident
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Param,
    Return,
}

/// Target type for `kind`, plus the source spelling when it could not be mapped.
fn type_name(kind: &TypeKind, target: Target, slot: Slot) -> (Option<String>, Option<String>) {
    let mapped = |rust: &str, python: &str, cpp: &str| match target {
        Target::Rust => rust.to_owned(),
        Target::Python => python.to_owned(),
        Target::Cpp => cpp.to_owned(),
    };
    match kind {
        TypeKind::Integer => (Some(mapped("i64", "int", "std::int64_t")), None),
        TypeKind::Float => (Some(mapped("f64", "float", "double")), None),
        TypeKind::Boolean => (Some(mapped("bool", "bool", "bool")), None),
        TypeKind::String => (
            Some(match (target, slot) {
                (Target::Rust, Slot::Param) => "&str".into(),
                (Target::Cpp, Slot::Param) => "const std::string&".into(),
                _ => mapped("String", "str", "std::string"),
            }),
            None,
        ),
        TypeKind::Void => match target {
            Target::Rust => (None, None),
            Target::Python => (Some("None".into()), None),
            Target::Cpp => (Some("void".into()), None),
        },
        TypeKind::Unknown => (placeholder(target), None),
        TypeKind::Custom(source) => (placeholder(target), Some(source.clone())),
    }
}

fn placeholder(target: Target) -> Option<String> {
    match target {
        Target::Rust => Some("Unmapped".into()),
        Target::Python => None,
        Target::Cpp => Some("std::any".into()),
    }
}

fn describe(kind: &TypeKind) -> String {
    match kind {
        TypeKind::Custom(source) => source.clone(),
        other => format!("{other:?}"),
    }
}

fn is_constructor(function: &Function) -> bool {
    function.owner.as_deref() == Some(function.name.as_str())
        || function.name == "__init__"
        || (function.name == "new" && function.owner.is_some())
}

struct Names(HashSet<String>);

impl Names {
    fn unique(&mut self, base: String) -> String {
        let mut candidate = base.clone();
        let mut counter = 2;
        while !self.0.insert(candidate.clone()) {
            candidate = format!("{base}_{counter}");
            counter += 1;
        }
        candidate
    }
}

struct RenderedParam {
    name: String,
    ty: Option<String>,
}

fn params(
    parameters: &[Parameter],
    target: Target,
    unmapped: &mut Vec<String>,
) -> Vec<RenderedParam> {
    let mut names = Names(HashSet::from(["self".to_string()]));
    parameters
        .iter()
        .map(|parameter| {
            let (ty, source) = type_name(&parameter.ty, target, Slot::Param);
            if let Some(source) = source {
                unmapped.push(format!("{}: {source}", parameter.name));
            }
            RenderedParam {
                name: names.unique(sanitize_ident(&parameter.name, target)),
                ty,
            }
        })
        .collect()
}

fn source_note(plan: &MigrationPlan, location: &SourceLocation) -> String {
    format!("{}:{}", plan.source.display(), location.start)
}

/// Signatures of a plan, falling back to name-only functions for old plans.
fn signatures(plan: &MigrationPlan) -> Vec<Function> {
    if !plan.signatures.is_empty() || plan.functions.is_empty() {
        return plan.signatures.clone();
    }
    plan.functions
        .iter()
        .map(|name| Function {
            name: name.clone(),
            owner: None,
            parameters: Vec::new(),
            return_type: TypeKind::Unknown,
            location: SourceLocation {
                file: plan.source.clone(),
                start: 0,
                end: 0,
            },
        })
        .collect()
}

/// Free functions first, then each owner with its methods, in source order.
fn group(functions: &[Function]) -> (Vec<&Function>, Vec<(String, Vec<&Function>)>) {
    let mut free = Vec::new();
    let mut owners: Vec<(String, Vec<&Function>)> = Vec::new();
    for function in functions {
        match &function.owner {
            None => free.push(function),
            Some(owner) => match owners.iter_mut().find(|(name, _)| name == owner) {
                Some((_, methods)) => methods.push(function),
                None => owners.push((owner.clone(), vec![function])),
            },
        }
    }
    (free, owners)
}

/// Renders the module for one source file in the plan's target language.
pub fn render_module(plan: &MigrationPlan) -> String {
    render_module_in(plan, &[])
}

fn render_module_in(plan: &MigrationPlan, namespace: &[String]) -> String {
    let Some(target) = Target::parse(&plan.to) else {
        return plan
            .functions
            .iter()
            .map(|name| format!("// TODO: migrate {name}\n"))
            .collect();
    };
    let functions = signatures(plan);
    let (free, owners) = group(&functions);
    let mut body = String::new();
    let mut needs_placeholder = false;
    let mut top_names = Names(HashSet::new());
    for function in &free {
        body.push_str(&render_function(
            plan,
            function,
            target,
            None,
            &mut top_names,
            &mut needs_placeholder,
        ));
    }
    for (owner, methods) in &owners {
        let owner_name = top_names.unique(sanitize_ident(owner, target));
        let mut method_names = Names(HashSet::new());
        let rendered: Vec<String> = methods
            .iter()
            .map(|method| {
                render_function(
                    plan,
                    method,
                    target,
                    Some(&owner_name),
                    &mut method_names,
                    &mut needs_placeholder,
                )
            })
            .collect();
        body.push_str(&match target {
            Target::Rust => format!(
                "pub struct {owner_name};\n\nimpl {owner_name} {{\n{}}}\n\n",
                indent(&rendered.join("\n"))
            ),
            Target::Python => format!("class {owner_name}:\n{}\n", indent(&rendered.join("\n"))),
            Target::Cpp => format!(
                "class {owner_name} {{\npublic:\n{}}};\n\n",
                indent(&rendered.join("\n"))
            ),
        });
    }
    let header = format!(
        "Migrated from {}: {}\nGenerated by PYLA. Bodies are stubs: port the behavior, then validate.",
        plan.from,
        plan.source.display()
    );
    let mut out = match target {
        Target::Rust => {
            let mut out = header
                .lines()
                .map(|line| format!("//! {line}\n"))
                .collect::<String>();
            out.push_str("#![allow(dead_code, unused_variables)]\n\n");
            if needs_placeholder {
                out.push_str("/// Placeholder for source types PYLA could not map. Replace before porting.\npub type Unmapped = ();\n\n");
            }
            out
        }
        Target::Python => format!("\"\"\"{header}\"\"\"\n\n"),
        Target::Cpp => {
            let mut out = header
                .lines()
                .map(|line| format!("// {line}\n"))
                .collect::<String>();
            out.push_str(
                "#include <any>\n#include <cstdint>\n#include <stdexcept>\n#include <string>\n\n",
            );
            if !namespace.is_empty() {
                out.push_str(&format!("namespace {} {{\n\n", namespace.join("::")));
            }
            out
        }
    };
    out.push_str(body.trim_end());
    out.push('\n');
    if target == Target::Cpp && !namespace.is_empty() {
        out.push_str(&format!("\n}}  // namespace {}\n", namespace.join("::")));
    }
    out
}

fn indent(text: &str) -> String {
    text.lines()
        .map(|line| {
            if line.is_empty() {
                "\n".to_string()
            } else {
                format!("    {line}\n")
            }
        })
        .collect()
}

fn render_function(
    plan: &MigrationPlan,
    function: &Function,
    target: Target,
    owner: Option<&str>,
    names: &mut Names,
    needs_placeholder: &mut bool,
) -> String {
    let mut unmapped = Vec::new();
    let parameters = params(&function.parameters, target, &mut unmapped);
    let (return_type, return_source) = type_name(&function.return_type, target, Slot::Return);
    if let Some(source) = return_source {
        unmapped.push(format!("return: {source}"));
    }
    *needs_placeholder |= parameters
        .iter()
        .any(|p| p.ty.as_deref() == Some("Unmapped"))
        || return_type.as_deref() == Some("Unmapped");
    let constructor = owner.is_some() && is_constructor(function);
    let note = source_note(plan, &function.location);
    let unmapped_note = if unmapped.is_empty() {
        String::new()
    } else {
        format!(" Unmapped source types: {}.", unmapped.join(", "))
    };
    let message = format!("port `{}` from {}", function.name, plan.from);
    match target {
        Target::Rust => {
            let name = if constructor {
                names.unique("new".into())
            } else {
                names.unique(sanitize_ident(&function.name, target))
            };
            let mut list: Vec<String> = Vec::new();
            if owner.is_some() && !constructor {
                list.push("&self".into());
            }
            list.extend(
                parameters
                    .iter()
                    .map(|p| format!("{}: {}", p.name, p.ty.as_deref().unwrap_or("Unmapped"))),
            );
            let returns = if constructor {
                " -> Self".to_string()
            } else {
                return_type
                    .map(|ty| format!(" -> {ty}"))
                    .unwrap_or_default()
            };
            format!(
                "/// Source: {note}.{unmapped_note}\npub fn {name}({}){returns} {{\n    todo!(\"{message}\")\n}}\n\n",
                list.join(", ")
            )
        }
        Target::Python => {
            let name = if constructor {
                names.unique("__init__".into())
            } else {
                names.unique(sanitize_ident(&function.name, target))
            };
            let mut list: Vec<String> = Vec::new();
            if owner.is_some() {
                list.push("self".into());
            }
            list.extend(parameters.iter().map(|p| match &p.ty {
                Some(ty) => format!("{}: {ty}", p.name),
                None => p.name.clone(),
            }));
            let returns = if constructor {
                " -> None".to_string()
            } else {
                return_type
                    .map(|ty| format!(" -> {ty}"))
                    .unwrap_or_default()
            };
            format!(
                "def {name}({}){returns}:\n    \"\"\"Source: {note}.{unmapped_note}\"\"\"\n    raise NotImplementedError(\"{message}\")\n\n\n",
                list.join(", ")
            )
        }
        Target::Cpp => {
            let list = parameters
                .iter()
                .map(|p| format!("{} {}", p.ty.as_deref().unwrap_or("std::any"), p.name))
                .collect::<Vec<_>>()
                .join(", ");
            let signature = match owner {
                Some(owner) if constructor => format!("{owner}({list})"),
                _ => format!(
                    "{} {}({list})",
                    return_type.as_deref().unwrap_or("void"),
                    names.unique(sanitize_ident(&function.name, target))
                ),
            };
            format!(
                "// Source: {note}.{unmapped_note}\n{signature} {{\n    throw std::logic_error(\"{message}\");\n}}\n\n"
            )
        }
    }
}

fn module_segment(name: &str, target: Target) -> String {
    let segment = sanitize_ident(name, target)
        .trim_start_matches("r#")
        .to_string();
    let reserved: &[&str] = match target {
        Target::Rust => &["lib", "main", "mod", "self", "super", "crate"],
        Target::Python => &["__init__"],
        Target::Cpp => &[],
    };
    if reserved.contains(&segment.as_str()) || target.keywords().contains(&segment.as_str()) {
        format!("{segment}_")
    } else {
        segment
    }
}

#[derive(Default)]
struct ModuleTree {
    children: BTreeMap<String, ModuleTree>,
}

impl ModuleTree {
    fn insert(&mut self, path: &[String]) {
        if let Some((first, rest)) = path.split_first() {
            self.children.entry(first.clone()).or_default().insert(rest);
        }
    }

    fn render(&self, depth: usize) -> String {
        let pad = "    ".repeat(depth);
        self.children
            .iter()
            .map(|(name, child)| {
                if child.children.is_empty() {
                    format!("{pad}pub mod {name};\n")
                } else {
                    format!(
                        "{pad}pub mod {name} {{\n{}{pad}}}\n",
                        child.render(depth + 1)
                    )
                }
            })
            .collect()
    }
}

/// Every file of a migrated project, as `(path relative to the output dir, contents)`.
pub fn build_project(
    plans: &[MigrationPlan],
    source_root: &Path,
    target: Target,
    project_name: &str,
) -> Vec<(PathBuf, String)> {
    let crate_name = {
        let name = module_segment(&project_name.to_ascii_lowercase(), Target::Rust);
        if name.trim_matches('_').is_empty() {
            "migrated".to_string()
        } else {
            name
        }
    };
    // Module path for each plan: sanitized directories + file stem, de-duplicated.
    let relative: Vec<PathBuf> = plans
        .iter()
        .map(|plan| {
            plan.source
                .strip_prefix(source_root)
                .ok()
                .filter(|rel| !rel.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(plan.source.file_name().unwrap_or_default()))
        })
        .collect();
    let dirs_of = |rel: &Path| -> Vec<String> {
        rel.parent()
            .into_iter()
            .flat_map(|parent| parent.components())
            .map(|component| module_segment(&component.as_os_str().to_string_lossy(), target))
            .collect()
    };
    let directory_paths: BTreeSet<Vec<String>> = relative
        .iter()
        .flat_map(|rel| {
            let dirs = dirs_of(rel);
            (1..=dirs.len())
                .map(move |len| dirs[..len].to_vec())
                .collect::<Vec<_>>()
        })
        .collect();
    let mut used = HashSet::new();
    let module_paths: Vec<Vec<String>> = relative
        .iter()
        .map(|rel| {
            let mut path = dirs_of(rel);
            let stem = rel
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let base = module_segment(&stem, target);
            let extension = rel
                .extension()
                .map(|e| e.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mut candidates = vec![base.clone(), format!("{base}_{extension}")];
            candidates.extend((2..).take(1000).map(|n| format!("{base}_{n}")));
            let chosen = candidates
                .into_iter()
                .find(|candidate| {
                    let mut full = path.clone();
                    full.push(candidate.clone());
                    !directory_paths.contains(&full) && !used.contains(&full)
                })
                .unwrap_or(base);
            path.push(chosen);
            used.insert(path.clone());
            path
        })
        .collect();

    let mut files = Vec::new();
    let mut checklist = format!(
        "# Migration checklist: {} → {}\n\nGenerated by PYLA. The generated code builds, but every body is a stub.\nPort each item, then validate with the target toolchain ({}).\n",
        plans.first().map_or("source", |plan| plan.from.as_str()),
        target.display(),
        match target {
            Target::Rust => "`cargo check` / `cargo test`",
            Target::Python => "`python -m compileall` / `pytest`",
            Target::Cpp => "`cmake -B build && cmake --build build`",
        }
    );
    let mut tree = ModuleTree::default();
    let mut cpp_sources = Vec::new();
    for ((plan, rel), module) in plans.iter().zip(&relative).zip(&module_paths) {
        let joined = module.join("/");
        let output = match target {
            Target::Rust => PathBuf::from(format!("src/{joined}.rs")),
            Target::Python => PathBuf::from(format!("{crate_name}/{joined}.py")),
            Target::Cpp => PathBuf::from(format!("src/{joined}.cpp")),
        };
        let namespace: Vec<String> = std::iter::once(crate_name.clone())
            .chain(module.iter().cloned())
            .collect();
        files.push((output.clone(), render_module_in(plan, &namespace)));
        tree.insert(module);
        if target == Target::Cpp {
            cpp_sources.push(output.display().to_string());
        }
        checklist.push_str(&format!(
            "\n## {} → {}\n\nSource language: {}. Semantic fidelity: {}.\n\n",
            rel.display(),
            output.display(),
            plan.from,
            match plan.semantic_fidelity {
                SemanticFidelity::Unknown => "unknown (manual port)",
                SemanticFidelity::PatternVerified => "pattern verified",
            }
        ));
        let functions = signatures(plan);
        if functions.is_empty() {
            checklist.push_str("- No functions detected; port module-level code by hand.\n");
        }
        for function in &functions {
            let qualified = function
                .owner
                .as_ref()
                .map_or(function.name.clone(), |owner| {
                    format!("{owner}::{}", function.name)
                });
            let parameters = function
                .parameters
                .iter()
                .map(|p| format!("{}: {}", p.name, describe(&p.ty)))
                .collect::<Vec<_>>()
                .join(", ");
            let unmapped: Vec<String> = function
                .parameters
                .iter()
                .map(|p| &p.ty)
                .chain(std::iter::once(&function.return_type))
                .filter_map(|ty| match ty {
                    TypeKind::Custom(source) => Some(format!("`{source}`")),
                    _ => None,
                })
                .collect();
            checklist.push_str(&format!(
                "- [ ] `{qualified}({parameters}) -> {}` (line {}){}\n",
                describe(&function.return_type),
                function.location.start,
                if unmapped.is_empty() {
                    String::new()
                } else {
                    format!(" — map types: {}", unmapped.join(", "))
                }
            ));
        }
    }
    match target {
        Target::Rust => {
            files.push((
                PathBuf::from("Cargo.toml"),
                format!("[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\n"),
            ));
            files.push((
                PathBuf::from("src/lib.rs"),
                format!(
                    "//! Generated by PYLA. See MIGRATION.md for the porting checklist.\n\n{}",
                    tree.render(0)
                ),
            ));
        }
        Target::Python => {
            files.push((
                PathBuf::from("pyproject.toml"),
                format!("[project]\nname = \"{}\"\nversion = \"0.1.0\"\nrequires-python = \">=3.9\"\n\n[build-system]\nrequires = [\"setuptools>=61\"]\nbuild-backend = \"setuptools.build_meta\"\n", crate_name.replace('_', "-")),
            ));
            let mut packages: BTreeSet<PathBuf> = BTreeSet::from([PathBuf::from(&crate_name)]);
            for module in &module_paths {
                for len in 1..module.len() {
                    packages.insert(PathBuf::from(&crate_name).join(module[..len].join("/")));
                }
            }
            for package in packages {
                files.push((package.join("__init__.py"), String::new()));
            }
        }
        Target::Cpp => {
            files.push((
                PathBuf::from("CMakeLists.txt"),
                format!(
                    "cmake_minimum_required(VERSION 3.16)\nproject({crate_name} LANGUAGES CXX)\n\nset(CMAKE_CXX_STANDARD 17)\nset(CMAKE_CXX_STANDARD_REQUIRED ON)\n\nadd_library({crate_name} STATIC\n{})\n",
                    cpp_sources.iter().map(|source| format!("    {source}\n")).collect::<String>()
                ),
            ));
        }
    }
    files.push((PathBuf::from("MIGRATION.md"), checklist));
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    fn function(
        name: &str,
        owner: Option<&str>,
        params: &[(&str, TypeKind)],
        ret: TypeKind,
    ) -> Function {
        Function {
            name: name.into(),
            owner: owner.map(Into::into),
            parameters: params
                .iter()
                .map(|(name, ty)| Parameter {
                    name: (*name).into(),
                    ty: ty.clone(),
                })
                .collect(),
            return_type: ret,
            location: SourceLocation {
                file: "src/a.py".into(),
                start: 3,
                end: 3,
            },
        }
    }

    fn plan(to: &str, source: &str, signatures: Vec<Function>) -> MigrationPlan {
        MigrationPlan {
            from: "Python".into(),
            to: to.into(),
            source: source.into(),
            functions: signatures.iter().map(|f| f.name.clone()).collect(),
            steps: Vec::new(),
            candidates: Vec::new(),
            semantic_fidelity: SemanticFidelity::Unknown,
            signatures,
        }
    }

    #[test]
    fn rust_module_is_typed_and_handles_keywords_and_owners() {
        let module = render_module(&plan(
            "rust",
            "src/a.py",
            vec![
                function(
                    "add",
                    None,
                    &[("a", TypeKind::Integer), ("type", TypeKind::String)],
                    TypeKind::Integer,
                ),
                function(
                    "load",
                    None,
                    &[("rows", TypeKind::Custom("list[int]".into()))],
                    TypeKind::Void,
                ),
                function(
                    "__init__",
                    Some("Box"),
                    &[("size", TypeKind::Float)],
                    TypeKind::Unknown,
                ),
                function("area", Some("Box"), &[], TypeKind::Float),
            ],
        ));
        assert!(
            module.contains("pub fn add(a: i64, r#type: &str) -> i64 {"),
            "{module}"
        );
        assert!(module.contains("pub fn load(rows: Unmapped) {"), "{module}");
        assert!(module.contains("pub type Unmapped = ();"));
        assert!(module.contains("Unmapped source types: rows: list[int]."));
        assert!(
            module.contains(
                "impl Box {\n    /// Source: src/a.py:3.\n    pub fn new(size: f64) -> Self {"
            ),
            "{module}"
        );
        assert!(module.contains("pub fn area(&self) -> f64 {"));
    }

    #[test]
    fn python_and_cpp_modules() {
        let signatures = vec![
            function(
                "owner",
                Some("Account"),
                &[("width", TypeKind::Integer)],
                TypeKind::String,
            ),
            function(
                "Account",
                Some("Account"),
                &[("name", TypeKind::String)],
                TypeKind::Unknown,
            ),
        ];
        let python = render_module(&plan("python", "a.cpp", signatures.clone()));
        assert!(
            python.contains("class Account:\n    def owner(self, width: int) -> str:"),
            "{python}"
        );
        assert!(
            python.contains("    def __init__(self, name: str) -> None:"),
            "{python}"
        );
        let cpp = render_module(&plan("cpp", "a.py", signatures));
        assert!(
            cpp.contains("    std::string owner(std::int64_t width) {"),
            "{cpp}"
        );
        assert!(
            cpp.contains("    Account(const std::string& name) {"),
            "{cpp}"
        );
    }

    #[test]
    fn project_layout_mirrors_dirs_and_avoids_collisions() {
        let plans = vec![
            plan(
                "rust",
                "/repo/lib.py",
                vec![function("f", None, &[], TypeKind::Void)],
            ),
            plan("rust", "/repo/pkg/util.py", vec![]),
            plan("rust", "/repo/pkg/util.cpp", vec![]),
            plan("rust", "/repo/pkg.py", vec![]),
            plan("rust", "/repo/my-mod/x.py", vec![]),
        ];
        let files = build_project(&plans, Path::new("/repo"), Target::Rust, "My Project");
        let paths: Vec<String> = files
            .iter()
            .map(|(path, _)| path.display().to_string())
            .collect();
        assert_eq!(
            paths,
            [
                "src/lib_.rs",
                "src/pkg/util.rs",
                "src/pkg/util_cpp.rs",
                "src/pkg_py.rs",
                "src/my_mod/x.rs",
                "Cargo.toml",
                "src/lib.rs",
                "MIGRATION.md"
            ]
        );
        let lib = &files
            .iter()
            .find(|(path, _)| path == Path::new("src/lib.rs"))
            .unwrap()
            .1;
        assert!(lib.contains("pub mod lib_;\npub mod my_mod {\n    pub mod x;\n}\npub mod pkg {\n    pub mod util;\n    pub mod util_cpp;\n}\npub mod pkg_py;\n"), "{lib}");
        let cargo = &files
            .iter()
            .find(|(path, _)| path == Path::new("Cargo.toml"))
            .unwrap()
            .1;
        assert!(cargo.contains("name = \"my_project\""));
        let checklist = &files.last().unwrap().1;
        assert!(
            checklist.contains("- [ ] `f() -> Void` (line 3)"),
            "{checklist}"
        );
    }
}
