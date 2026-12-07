//! Lightweight, deterministic signature extraction for Rust, C++ and Python.
//!
//! These are structural parsers, not compilers: they recover function names, owning
//! types, parameter names/types and return types from common code shapes, including
//! signatures that span several lines. Anything they cannot classify maps to
//! `TypeKind::Unknown` or `TypeKind::Custom` instead of guessing.

use pyla_ir::{Function, NodeKind, Parameter, Program, SourceLocation, TypeKind};
use std::path::Path;

const MAX_SIGNATURE_LINES: usize = 20;

/// Splits on `separator` at bracket depth zero.
fn split_top_level(text: &str, separator: char, angle_brackets: bool) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (index, character) in text.char_indices() {
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            '<' if angle_brackets => depth += 1,
            '>' if angle_brackets && !text[..index].ends_with('-') => depth -= 1,
            c if c == separator && depth == 0 => {
                parts.push(&text[start..index]);
                start = index + character.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

/// Index of the `)` matching the `(` at `open`.
fn matching_paren(text: &str, open: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (index, character) in text[open..].char_indices() {
        match character {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + index);
                }
            }
            _ => {}
        }
    }
    None
}

/// Strips `//` comments and string contents so brace counting ignores them.
fn code_only(line: &str, hash_comments: bool) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(character) = chars.next() {
        if let Some(open) = quote {
            if character == '\\' {
                chars.next();
            } else if character == open {
                quote = None;
            }
            continue;
        }
        match character {
            '/' if !hash_comments && chars.peek() == Some(&'/') => break,
            '#' if hash_comments => break,
            '"' => quote = Some('"'),
            '\'' if hash_comments => quote = Some('\''),
            _ => out.push(character),
        }
    }
    out
}

fn is_ident(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|first| first.is_alphabetic() || first == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_')
}

fn location(path: &Path, start: usize, end: usize) -> SourceLocation {
    SourceLocation {
        file: path.to_path_buf(),
        start,
        end,
    }
}

/// Joins lines from `start` until `done` holds for the accumulated text.
fn gather(
    lines: &[&str],
    start: usize,
    first: &str,
    done: impl Fn(&str) -> bool,
) -> (String, usize) {
    let mut text = first.to_string();
    let mut last = start;
    while !done(&text) && last + 1 < lines.len() && last - start < MAX_SIGNATURE_LINES {
        last += 1;
        text.push(' ');
        text.push_str(lines[last].trim());
    }
    (text, last)
}

/// Tracks `impl`/`class` blocks by brace depth to attribute methods to their owner.
#[derive(Default)]
struct OwnerStack {
    depth: i32,
    pending: Option<String>,
    stack: Vec<(String, i32)>,
}

impl OwnerStack {
    fn current(&self) -> Option<String> {
        self.stack.last().map(|(name, _)| name.clone())
    }

    fn feed(&mut self, code: &str) {
        for character in code.chars() {
            match character {
                '{' => {
                    self.depth += 1;
                    if let Some(name) = self.pending.take() {
                        self.stack.push((name, self.depth));
                    }
                }
                '}' => {
                    self.stack.retain(|(_, depth)| *depth < self.depth);
                    self.depth -= 1;
                }
                ';' => self.pending = None,
                _ => {}
            }
        }
    }
}

// ---------------------------------------------------------------- Rust

pub fn rust_type_kind(text: &str) -> TypeKind {
    let mut text = text.trim();
    loop {
        let before = text;
        text = text.trim_start_matches('&').trim_start();
        if let Some(rest) = text.strip_prefix('\'') {
            text = rest
                .trim_start_matches(|c: char| c.is_alphanumeric() || c == '_')
                .trim_start();
        }
        text = text.strip_prefix("mut ").unwrap_or(text).trim_start();
        text = text.strip_prefix("dyn ").unwrap_or(text).trim_start();
        if text == before {
            break;
        }
    }
    match text {
        "" => TypeKind::Unknown,
        "()" => TypeKind::Void,
        "bool" => TypeKind::Boolean,
        "f32" | "f64" => TypeKind::Float,
        "str" | "String" | "std::string::String" => TypeKind::String,
        "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64" | "u128"
        | "usize" => TypeKind::Integer,
        other => TypeKind::Custom(other.to_owned()),
    }
}

fn rust_impl_owner(code: &str) -> Option<String> {
    let rest = code
        .trim_start()
        .strip_prefix("unsafe ")
        .unwrap_or(code.trim_start());
    let rest = rest.strip_prefix("impl")?;
    if !rest.starts_with([' ', '<']) {
        return None;
    }
    let mut rest = rest.trim_start();
    if rest.starts_with('<') {
        let mut depth = 0;
        let end = rest.char_indices().find_map(|(index, c)| {
            match c {
                '<' => depth += 1,
                '>' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(index + 1);
                    }
                }
                _ => {}
            }
            None
        })?;
        rest = rest[end..].trim_start();
    }
    let target = rest.split(" for ").last()?.trim();
    let path: String = target
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == ':')
        .collect();
    path.rsplit("::")
        .next()
        .filter(|name| is_ident(name))
        .map(str::to_owned)
}

fn rust_fn_offset(trimmed: &str) -> Option<usize> {
    let mut search = 0;
    while let Some(found) = trimmed[search..].find("fn ") {
        let at = search + found;
        let prefix = &trimmed[..at];
        let qualifiers_only = prefix.split_whitespace().all(|token| {
            matches!(
                token,
                "pub" | "async" | "const" | "unsafe" | "extern" | "default"
            ) || token.starts_with("pub(")
                || (token.starts_with('"') && token.ends_with('"'))
        });
        if qualifiers_only && (at == 0 || prefix.ends_with(' ')) {
            return Some(at);
        }
        search = at + 3;
    }
    None
}

pub(crate) fn parse_rust(source: &str, path: &Path) -> Program {
    let mut program = Program::new("Rust", path.to_path_buf(), source.len());
    let lines: Vec<&str> = source.lines().collect();
    let mut owners = OwnerStack::default();
    for (index, line) in lines.iter().enumerate() {
        let code = code_only(line, false);
        if let Some(owner) = rust_impl_owner(&code) {
            owners.pending = Some(owner);
        }
        let trimmed = line.trim_start();
        if let Some(at) = rust_fn_offset(trimmed).filter(|_| !trimmed.starts_with("//")) {
            let rest = &trimmed[at + 3..];
            let name: String = rest
                .trim_start()
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                let (signature, last) = gather(&lines, index, rest, |text| {
                    text.contains('{') || text.contains(';')
                });
                let (parameters, return_type) = rust_signature(&signature, &name);
                program.nodes.push(NodeKind::Function(Function {
                    name,
                    owner: owners.current(),
                    parameters,
                    return_type,
                    location: location(path, index + 1, last + 1),
                }));
            }
        }
        owners.feed(&code);
    }
    program
}

fn rust_signature(signature: &str, name: &str) -> (Vec<Parameter>, TypeKind) {
    let after_name = signature.find(name).map_or(0, |at| at + name.len());
    // Skip generics `<...>` before the parameter list.
    let mut depth = 0i32;
    let open = signature[after_name..]
        .char_indices()
        .find_map(|(index, c)| {
            match c {
                '<' => depth += 1,
                '>' => depth -= 1,
                '(' if depth == 0 => return Some(after_name + index),
                _ => {}
            }
            None
        });
    let Some(open) = open else {
        return (Vec::new(), TypeKind::Unknown);
    };
    let Some(close) = matching_paren(signature, open) else {
        return (Vec::new(), TypeKind::Unknown);
    };
    let parameters = split_top_level(&signature[open + 1..close], ',', true)
        .into_iter()
        .filter_map(|parameter| {
            let parameter = parameter.trim();
            let (pattern, ty) = parameter.split_once(':')?;
            let pattern = pattern.trim().trim_start_matches("mut ").trim();
            if pattern.ends_with("self") {
                return None;
            }
            Some(Parameter {
                name: pattern.to_owned(),
                ty: rust_type_kind(ty),
            })
        })
        .collect();
    let tail = &signature[close + 1..];
    let tail_end = ["{", ";", " where "]
        .iter()
        .filter_map(|marker| tail.find(marker))
        .min()
        .unwrap_or(tail.len());
    let return_type = tail[..tail_end]
        .trim()
        .strip_prefix("->")
        .map_or(TypeKind::Void, rust_type_kind);
    (parameters, return_type)
}

// ---------------------------------------------------------------- C++

const CPP_SPECIFIERS: &[&str] = &[
    "explicit",
    "virtual",
    "static",
    "inline",
    "constexpr",
    "consteval",
    "friend",
    "extern",
    "[[nodiscard]]",
];

pub fn cpp_type_kind(type_text: &str) -> TypeKind {
    let is_char_pointer = type_text.contains("char") && type_text.contains('*');
    let normalized = type_text
        .split_whitespace()
        .filter(|token| *token != "const" && !CPP_SPECIFIERS.contains(token))
        .collect::<Vec<_>>()
        .join(" ")
        .replace(['&', '*'], "");
    let normalized = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
    match normalized.as_str() {
        "" => TypeKind::Unknown,
        "void" => TypeKind::Void,
        "bool" => TypeKind::Boolean,
        "float" | "double" | "long double" => TypeKind::Float,
        "std::string" | "string" | "std::string_view" => TypeKind::String,
        "char" if is_char_pointer => TypeKind::String,
        "char" | "short" | "int" | "long" | "long long" | "unsigned" | "unsigned int"
        | "unsigned long" | "unsigned long long" | "size_t" | "std::size_t" | "int32_t"
        | "int64_t" | "uint32_t" | "uint64_t" | "std::int32_t" | "std::int64_t" => {
            TypeKind::Integer
        }
        other => TypeKind::Custom(other.to_owned()),
    }
}

fn cpp_class_owner(code: &str) -> Option<String> {
    let trimmed = code.trim_start();
    let rest = trimmed
        .strip_prefix("class ")
        .or_else(|| trimmed.strip_prefix("struct "))?;
    if rest.trim_end().ends_with(';') {
        return None; // forward declaration
    }
    let name: String = rest
        .trim_start()
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    is_ident(&name).then_some(name)
}

const CPP_NOT_FUNCTIONS: &[&str] = &[
    "if",
    "for",
    "while",
    "switch",
    "catch",
    "sizeof",
    "return",
    "else",
    "new",
    "delete",
    "throw",
    "do",
    "case",
    "alignof",
    "decltype",
    "static_assert",
    "defined",
];

pub(crate) fn parse_cpp(source: &str, path: &Path) -> Program {
    let mut program = Program::new("C++", path.to_path_buf(), source.len());
    let lines: Vec<&str> = source.lines().collect();
    let mut owners = OwnerStack::default();
    for (index, line) in lines.iter().enumerate() {
        let code = code_only(line, false);
        if let Some(owner) = cpp_class_owner(&code) {
            owners.pending = Some(owner);
        }
        if let Some(function) = cpp_function(&lines, index, &code, path, owners.current()) {
            program.nodes.push(NodeKind::Function(function));
        }
        owners.feed(&code);
    }
    program
}

fn cpp_function(
    lines: &[&str],
    index: usize,
    code: &str,
    path: &Path,
    enclosing: Option<String>,
) -> Option<Function> {
    let trimmed = code.trim();
    if trimmed.starts_with('#') || trimmed.starts_with("//") || trimmed.starts_with('*') {
        return None;
    }
    let open = code.find('(')?;
    let prefix = code[..open].trim_end();
    if prefix.contains('=') || prefix.contains('"') || prefix.contains('.') || prefix.contains("->")
    {
        return None;
    }
    let qualified: String = prefix
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == ':' || *c == '~')
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let qualified = qualified.trim_start_matches(':');
    let (owner, name) = match qualified.rsplit_once("::") {
        Some((owner, name)) => (
            owner.rsplit("::").next().map(str::to_owned).or(enclosing),
            name,
        ),
        None => (enclosing, qualified),
    };
    if !is_ident(name) || CPP_NOT_FUNCTIONS.contains(&name) {
        return None; // includes destructors (`~T`) and operators
    }

    let (signature, mut last) = gather(lines, index, code, |text| {
        text.find('(')
            .and_then(|open| matching_paren(text, open))
            .is_some()
    });
    let close = matching_paren(&signature, open)?;
    let mut tail = signature[close + 1..].trim().to_string();
    if tail.is_empty() {
        // Body brace or initializer list on the next non-empty line.
        let next = lines[last + 1..]
            .iter()
            .position(|line| !line.trim().is_empty())?;
        last += 1 + next;
        tail = lines[last].trim().to_string();
    }
    let accepted = tail.starts_with('{')
        || (tail.starts_with(':') && !tail.starts_with("::"))
        || [
            "const", "noexcept", "override", "final", "->", "&", "try", "requires",
        ]
        .iter()
        .any(|keyword| tail.starts_with(keyword));
    if !accepted || tail.trim_end().ends_with(';') && !tail.contains('{') {
        return None;
    }

    let name_start = prefix.len() - qualified.len();
    let return_text = prefix[..name_start].trim();
    let return_type = match tail.split_once("->") {
        Some((_, trailing)) if return_text == "auto" => {
            cpp_type_kind(trailing.split('{').next().unwrap_or_default())
        }
        _ => cpp_type_kind(return_text),
    };
    let parameters = split_top_level(&signature[open + 1..close], ',', true)
        .into_iter()
        .enumerate()
        .filter_map(|(position, parameter)| cpp_parameter(position, parameter))
        .collect();
    Some(Function {
        name: name.to_owned(),
        owner,
        parameters,
        return_type,
        location: location(path, index + 1, last + 1),
    })
}

fn cpp_parameter(position: usize, parameter: &str) -> Option<Parameter> {
    let parameter = split_top_level(parameter, '=', true)[0].trim();
    if parameter.is_empty() || parameter == "void" || parameter == "..." {
        return None;
    }
    let last = parameter.split_whitespace().next_back().unwrap_or_default();
    let candidate = last.trim_start_matches(['*', '&']);
    let has_name = parameter.split_whitespace().count() > 1 && is_ident(candidate);
    let (name, type_text) = if has_name {
        (
            candidate.to_owned(),
            format!(
                "{}{}",
                parameter[..parameter.len() - last.len()].trim(),
                &last[..last.len() - candidate.len()]
            ),
        )
    } else {
        (format!("arg{position}"), parameter.to_owned())
    };
    Some(Parameter {
        name,
        ty: cpp_type_kind(&type_text),
    })
}

// ---------------------------------------------------------------- Python

pub fn python_type_kind(text: &str) -> TypeKind {
    match text.trim().trim_matches(['"', '\'']) {
        "" => TypeKind::Unknown,
        "int" => TypeKind::Integer,
        "float" => TypeKind::Float,
        "bool" => TypeKind::Boolean,
        "str" => TypeKind::String,
        "None" => TypeKind::Void,
        other => TypeKind::Custom(other.to_owned()),
    }
}

pub(crate) fn parse_python(source: &str, path: &Path) -> Program {
    let mut program = Program::new("Python", path.to_path_buf(), source.len());
    let lines: Vec<&str> = source.lines().collect();
    let mut classes: Vec<(usize, String)> = Vec::new();
    let mut continuation = 0i32;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        let code = code_only(line, true);
        let in_continuation = continuation > 0;
        continuation += code.matches(['(', '[', '{']).count() as i32
            - code.matches([')', ']', '}']).count() as i32;
        continuation = continuation.max(0);
        if trimmed.is_empty() || trimmed.starts_with('#') || in_continuation {
            continue;
        }
        classes.retain(|(class_indent, _)| *class_indent < indent);
        if let Some(rest) = trimmed.strip_prefix("class ") {
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                classes.push((indent, name));
            }
            continue;
        }
        let Some(rest) = trimmed
            .strip_prefix("def ")
            .or_else(|| trimmed.strip_prefix("async def "))
        else {
            continue;
        };
        let name: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if name.is_empty() {
            continue;
        }
        let (signature, last) = gather(&lines, index, rest, |text| {
            text.find('(')
                .and_then(|open| matching_paren(text, open))
                .is_some_and(|close| text[close..].contains(':'))
        });
        let owner = classes.last().map(|(_, name)| name.clone());
        let (parameters, return_type) = python_signature(&signature, owner.is_some());
        program.nodes.push(NodeKind::Function(Function {
            name,
            owner,
            parameters,
            return_type,
            location: location(path, index + 1, last + 1),
        }));
    }
    program
}

fn python_signature(signature: &str, is_method: bool) -> (Vec<Parameter>, TypeKind) {
    let Some(open) = signature.find('(') else {
        return (Vec::new(), TypeKind::Unknown);
    };
    let Some(close) = matching_paren(signature, open) else {
        return (Vec::new(), TypeKind::Unknown);
    };
    let parameters = split_top_level(&signature[open + 1..close], ',', false)
        .into_iter()
        .enumerate()
        .filter_map(|(position, parameter)| {
            let parameter = split_top_level(parameter, '=', false)[0].trim();
            let parameter = parameter.trim_start_matches('*').trim();
            let (name, annotation) = parameter
                .split_once(':')
                .map_or((parameter, ""), |(name, ty)| (name.trim(), ty.trim()));
            if name.is_empty()
                || name == "/"
                || (is_method && position == 0 && (name == "self" || name == "cls"))
            {
                return None;
            }
            Some(Parameter {
                name: name.to_owned(),
                ty: python_type_kind(annotation),
            })
        })
        .collect();
    let tail = &signature[close + 1..];
    let return_type = tail
        .trim_start()
        .strip_prefix("->")
        .map_or(TypeKind::Unknown, |rest| {
            python_type_kind(rest.rsplit_once(':').map_or(rest, |(ty, _)| ty))
        });
    (parameters, return_type)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn functions(program: &Program) -> Vec<&Function> {
        program.functions().collect()
    }

    #[test]
    fn rust_signatures_owners_and_multiline() {
        let source = "pub struct S;\n\
impl<T: Clone> Trait for S {\n\
    pub(crate) async fn run(&mut self, count: usize, name: &'a str) -> Result<(), E> {\n\
    }\n\
}\n\
fn plain() {}\n\
fn long<T>(\n    a: f64,\n    mut b: Vec<(u8, u8)>,\n) -> bool\nwhere T: Copy {\n}\n\
// fn commented() {}\n\
let f = |x| x; let s = \"fn fake()\";\n";
        let program = parse_rust(source, Path::new("a.rs"));
        let found = functions(&program);
        assert_eq!(found.len(), 3, "{found:?}");
        assert_eq!(found[0].name, "run");
        assert_eq!(found[0].owner.as_deref(), Some("S"));
        assert_eq!(found[0].parameters.len(), 2);
        assert_eq!(found[0].parameters[0].ty, TypeKind::Integer);
        assert_eq!(found[0].parameters[1].ty, TypeKind::String);
        assert_eq!(found[1].owner, None);
        assert_eq!(found[1].return_type, TypeKind::Void);
        assert_eq!(found[2].name, "long");
        assert_eq!(found[2].parameters[0].ty, TypeKind::Float);
        assert_eq!(found[2].parameters[1].name, "b");
        assert_eq!(found[2].return_type, TypeKind::Boolean);
        assert_eq!((found[2].location.start, found[2].location.end), (7, 11));
    }

    #[test]
    fn cpp_skips_declarations_calls_and_keeps_owners() {
        let source = "#include <string>\n\
int declared(int x);\n\
class Account {\npublic:\n\
    explicit Account(const std::string& owner) : owner_(owner) {}\n\
    ~Account() {}\n\
    bool valid() const {\n        helper(1);\n        return check(owner_);\n    }\n\
};\n\
std::string Account::name(\n    int width,\n    double scale = 1.0)\n{\n    return \"\";\n}\n";
        let program = parse_cpp(source, Path::new("a.cpp"));
        let found = functions(&program);
        let names: Vec<_> = found
            .iter()
            .map(|f| (f.owner.as_deref(), f.name.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                (Some("Account"), "Account"),
                (Some("Account"), "valid"),
                (Some("Account"), "name")
            ]
        );
        assert_eq!(found[2].return_type, TypeKind::String);
        assert_eq!(found[2].parameters[1].name, "scale");
        assert_eq!(found[2].parameters[1].ty, TypeKind::Float);
        assert_eq!(found[2].location.end, 15);
    }

    #[test]
    fn python_annotations_methods_and_multiline() {
        let source = "class Box:\n    def size(self, scale: float = 1.0) -> int:\n        return 1\n\n\
async def fetch(\n    url: str,\n    *args,\n    retries: int = 3,\n    **kw,\n) -> None:\n    pass\n\
def untyped(a, b=2):\n    return a\n";
        let program = parse_python(source, Path::new("a.py"));
        let found = functions(&program);
        assert_eq!(found.len(), 3);
        assert_eq!(found[0].owner.as_deref(), Some("Box"));
        assert_eq!(found[0].parameters.len(), 1);
        assert_eq!(found[0].parameters[0].ty, TypeKind::Float);
        assert_eq!(found[0].return_type, TypeKind::Integer);
        assert_eq!(found[1].owner, None);
        let names: Vec<_> = found[1]
            .parameters
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(names, ["url", "args", "retries", "kw"]);
        assert_eq!(found[1].return_type, TypeKind::Void);
        assert_eq!(found[2].parameters[1].ty, TypeKind::Unknown);
        assert_eq!(found[2].return_type, TypeKind::Unknown);
    }
}
