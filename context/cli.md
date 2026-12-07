# CLI Reference

Run commands from the workspace root. PYLA uses a typed Clap CLI, so
`--help` and `--version` are available globally:

```text
cargo run -p pyla -- analyze <path>
cargo run -p pyla -- analyze <path> --json
cargo run -p pyla -- migrate <path> --to=<rust|python|cpp>
cargo run -p pyla -- migrate <path> --to=<language> --output=<directory>
cargo run -p pyla -- migrate <path> --to=<language> --output=<directory> --dry-run
cargo run -p pyla -- refactor rename <old> <new> [path] [--language L] [--dry-run]
cargo run -p pyla -- refactor move <name> <from-file> <to-file> [--path P] [--dry-run | --approve]
cargo run -p pyla -- history [--project P]
cargo run -p pyla -- undo <changeset-id> [--project P]
cargo run -p pyla -- optimize <python-file> --json
cargo run -p pyla -- validate <path> --language=<rust|python|cpp> --json
cargo run -p pyla -- compare <case-file.json> --json
cargo run -p pyla -- worktree create <repository> <path> <branch>
cargo run -p pyla -- worktree status <repository> <path>
cargo run -p pyla -- worktree remove <repository> <path>
cargo run -p pyla -- --help
cargo run -p pyla -- --version
```

`--json` is intended for automation, dashboards, CI, and security tooling.
Commands use non-zero exit status for operational errors and failed
differential validation.

## Refactoring and migration workflow

Every refactor is planned as one **change set** covering all affected files:

1. `--dry-run` prints a unified diff and warnings (mentions in comments or
   strings that were not rewritten). Nothing is written.
2. Applying checks every file's content hash first. Then it writes each file
   through a temp file and rename. Any failure restores every touched file.
3. The project is validated with its toolchain (`cargo check`,
   `python3 -m compileall`, `cmake --build`). The toolchain is inferred from the
   changed files, or set with `--validate <lang>`. A failure or a missing
   toolchain rolls the change back. `--no-validate` skips this step.
4. The change set is recorded in `<project>/.pyla/history.json`, with the
   before and after contents under `.pyla/history/`. `pyla undo <id>` reverts it.
   Undo refuses if a file was edited after the change set was applied.

Add `--worktree <dir> --branch <name>` to replay the change set in a new git
worktree created from `HEAD` instead of the working tree. On success the branch
is left for review. On failure the worktree and branch are removed. Files with
uncommitted edits in the main checkout fail the hash check rather than being
overwritten.

Refactors:

- `rename` renames a function and every identifier reference in files of the
  same language. It skips comments and string literals, and rejects keywords or
  a new name that is already used anywhere in scope. If the name is defined in
  several languages it is ambiguous; pass `--language`.
- `move` moves one function (with doc comments, attributes or decorators) to
  another file of the same language. It does not update imports, so applying
  requires `--approve` after reviewing the dry run.

`migrate --output` writes a buildable project skeleton: `Cargo.toml` +
`src/lib.rs`, `pyproject.toml` + package `__init__.py` files, or
`CMakeLists.txt`. The source directory layout is mirrored, signatures are
typed, and `MIGRATION.md` lists every function to port. All files are created,
or none are: an existing destination aborts the run before anything is written.

All file walks skip `.git`, `target`, `node_modules`, `__pycache__`, `.venv`,
`build`, `dist`, `.pyla` and similar directories, and honor `.gitignore` files.

## npm wrapper

The `npm/pyla` package exposes the native CLI to Node.js. Install/build the
Rust binary first, put it on `PATH` or set `PYLA_BIN`, then use:

```js
const { analyze, refactorRename, undo } = require("@pyla/cli");
const report = analyze(".");
const preview = refactorRename("area", "square", ".", { dryRun: true });
const applied = refactorRename("area", "square", ".", { validate: "python" });
undo(applied.changeset_id, ".");
```

The wrapper always requests JSON and throws on process, timeout, exit-status,
or JSON parsing failures.

## MCP server and agent skill

The `npm/pyla-mcp` package exposes PYLA as MCP tools for compatible agents:

```bash
npm install -g ./npm/pyla-mcp
pyla-mcp
```

The agent guidance is in `skills/pyla/SKILL.md`. It requires an isolated
worktree before autonomous changes and treats compilation as distinct from
semantic verification.

To install the native Rust CLI directly:

```bash
cargo install --path crates/pyla-cli
pyla --help
```

Alternatively, install the npm wrapper globally after building the native
binary:

```bash
npm install -g ./npm/pyla
export PYLA_BIN="$PWD/target/debug/pyla"
pyla --help
```
