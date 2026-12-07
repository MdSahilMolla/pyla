//! Deterministic, ignore-aware source walker shared by analysis, migration and refactoring.
//!
//! Skips build output, dependency and VCS directories and honors `.gitignore` files
//! (root and nested; `*`, `**`, `?`, `[...]`, `!negation`, trailing `/`, leading `/`).
//! Symlinked directories are not followed, so link cycles cannot hang a walk.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Directory names never descended into.
pub const DEFAULT_SKIPPED_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".pyla",
    ".idea",
    ".vscode",
    ".venv",
    "venv",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    "__pycache__",
    "node_modules",
    "target",
    "build",
    "dist",
    "cmake-build-debug",
    "cmake-build-release",
];

#[derive(Debug, Clone)]
struct Rule {
    base: PathBuf,
    pattern: String,
    anchored: bool,
    dir_only: bool,
    negate: bool,
}

impl Rule {
    fn parse(base: &Path, line: &str) -> Option<Self> {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let (negate, line) = match line.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, line.strip_prefix('\\').unwrap_or(line)),
        };
        let (dir_only, line) = match line.strip_suffix('/') {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        let anchored = line.contains('/');
        let pattern = line.trim_start_matches('/').to_string();
        (!pattern.is_empty()).then(|| Self {
            base: base.to_path_buf(),
            pattern,
            anchored,
            dir_only,
            negate,
        })
    }

    fn matches(&self, path: &Path, is_dir: bool) -> bool {
        if self.dir_only && !is_dir {
            return false;
        }
        let Ok(relative) = path.strip_prefix(&self.base) else {
            return false;
        };
        let relative = relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if self.anchored {
            glob(self.pattern.as_bytes(), relative.as_bytes())
        } else {
            let name = relative.rsplit('/').next().unwrap_or(&relative);
            glob(self.pattern.as_bytes(), name.as_bytes())
        }
    }
}

/// Glob match: `**` crosses `/`, `*` and `?` do not, `[abc]`/`[a-z]`/`[!a]` classes.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) if rest.first() == Some(&b'*') => {
            let rest = rest[1..].strip_prefix(b"/").unwrap_or(&rest[1..]);
            (0..=text.len()).any(|skip| glob(rest, &text[skip..]))
        }
        Some((b'*', rest)) => (0..=text.len())
            .take_while(|&skip| skip == 0 || text[skip - 1] != b'/')
            .any(|skip| glob(rest, &text[skip..])),
        Some((b'?', rest)) => text.first().is_some_and(|&c| c != b'/') && glob(rest, &text[1..]),
        Some((b'[', rest)) => {
            let Some(close) = rest.iter().skip(1).position(|&c| c == b']').map(|i| i + 1) else {
                return text.first() == Some(&b'[') && glob(rest, &text[1..]);
            };
            let Some(&c) = text.first() else { return false };
            let (negated, class) = match rest[..close].split_first() {
                Some((b'!' | b'^', class)) => (true, class),
                _ => (false, &rest[..close]),
            };
            let mut hit = false;
            let mut index = 0;
            while index < class.len() {
                if index + 2 < class.len() && class[index + 1] == b'-' {
                    hit |= class[index] <= c && c <= class[index + 2];
                    index += 3;
                } else {
                    hit |= class[index] == c;
                    index += 1;
                }
            }
            hit != negated && c != b'/' && glob(&rest[close + 1..], &text[1..])
        }
        Some((&literal, rest)) => text.first() == Some(&literal) && glob(rest, &text[1..]),
    }
}

fn ignored(rules: &[Rule], path: &Path, is_dir: bool) -> bool {
    rules
        .iter()
        .rev()
        .find(|rule| rule.matches(path, is_dir))
        .is_some_and(|rule| !rule.negate)
}

/// Every non-ignored regular file under `root`, sorted. A file `root` is returned as-is.
pub fn walk_sources(root: &Path) -> io::Result<Vec<PathBuf>> {
    if !root.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("path does not exist: {}", root.display()),
        ));
    }
    if root.is_file() {
        return Ok(vec![root.to_path_buf()]);
    }
    let mut files = Vec::new();
    walk(root, &mut Vec::new(), &mut files)?;
    files.sort();
    Ok(files)
}

fn walk(dir: &Path, rules: &mut Vec<Rule>, files: &mut Vec<PathBuf>) -> io::Result<()> {
    let inherited = rules.len();
    if let Ok(text) = fs::read_to_string(dir.join(".gitignore")) {
        rules.extend(text.lines().filter_map(|line| Rule::parse(dir, line)));
    }
    let mut entries = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let file_type = entry.file_type()?;
        let is_dir = if file_type.is_symlink() {
            // Follow symlinked files, never symlinked directories.
            if fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
                false
            } else {
                continue;
            }
        } else {
            file_type.is_dir()
        };
        if is_dir {
            let name = entry.file_name();
            if DEFAULT_SKIPPED_DIRS.contains(&name.to_string_lossy().as_ref())
                || ignored(rules, &path, true)
            {
                continue;
            }
            walk(&path, rules, files)?;
        } else if !ignored(rules, &path, false) {
            files.push(path);
        }
    }
    rules.truncate(inherited);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_semantics() {
        assert!(glob(b"*.py", b"main.py"));
        assert!(!glob(b"*.py", b"a/main.py"));
        assert!(glob(b"**/gen.rs", b"a/b/gen.rs"));
        assert!(glob(b"**/gen.rs", b"gen.rs"));
        assert!(glob(b"src/**", b"src/a/b"));
        assert!(glob(b"file?.[ch]", b"file1.c"));
        assert!(!glob(b"file?.[!ch]", b"file1.c"));
    }

    #[test]
    fn skips_default_dirs_and_gitignored_paths() {
        let root = std::env::temp_dir().join(format!("pyla-walk-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["src/gen", "node_modules/pkg", "target/debug", "sub"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in [
            "src/main.rs",
            "src/gen/out.rs",
            "src/keep.log",
            "src/drop.log",
            "node_modules/pkg/index.py",
            "target/debug/build.rs",
            "sub/a.py",
            "sub/secret.py",
        ] {
            fs::write(root.join(file), "x").unwrap();
        }
        fs::write(
            root.join(".gitignore"),
            "# comment\n/src/gen/\n*.log\n!keep.log\n",
        )
        .unwrap();
        fs::write(root.join("sub/.gitignore"), "secret.py\n").unwrap();
        let found: Vec<_> = walk_sources(&root)
            .unwrap()
            .into_iter()
            .map(|path| {
                path.strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(
            found,
            [
                ".gitignore",
                "src/keep.log",
                "src/main.rs",
                "sub/.gitignore",
                "sub/a.py"
            ]
        );
        fs::remove_dir_all(root).unwrap();
    }
}
