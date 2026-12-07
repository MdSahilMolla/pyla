# PYLA Roadmap

## Implemented

- Rust workspace and shared IR
- Rust, C++, and Python adapter registry
- Deterministic recursive analysis
- Diagnostics and suggestions
- JSON reports
- Migration plans and isolated output stubs
- Python loop/modulo optimization candidates with PyO3 output
- Native Rust/Python/C++ validation hooks
- Hash-checked patches and transactional rollback
- Git worktree create/status/remove
- Rule success/failure statistics
- Differential output verification
- Signature-aware frontends (params, types, owners, multi-line) for all languages
- Atomic multi-file change sets with preflight hash checks, diff preview and
  automatic rollback
- Refactor rules: project-wide `rename` and `move` (function)
- Validate-then-keep pipeline in place or in an isolated worktree branch
- Persistent history and rule statistics (`.pyla/history.json`) with `undo`
- Typed migration output: mirrored layout, project skeleton, `MIGRATION.md`
- Ignore-aware source walker (`.gitignore`, build and dependency dirs)

## Next milestones

1. Replace lightweight frontends with Rust Analyzer/Clang/Python AST-backed
   semantic adapters.
2. Add a first truly semantics-preserving transformation with fixtures,
   differential tests, and rollback tests.
3. Add sandboxed validators with timeouts, memory limits, network policy, and
   explicit trust configuration.
4. Run project tests (not only compile checks) and differential cases as part of
   the validate-then-keep pipeline.
5. Extend dependency/API mapping beyond scalar types for Python, Rust, and C++
   migrations, and update imports in `move`.
6. Add LSP and library APIs.
7. Add C++ bindings through a stable C ABI.

“Self-improving” means deterministic measurement, regression testing, and
controlled rule promotion. It does not mean silently changing trusted safety
criteria.
