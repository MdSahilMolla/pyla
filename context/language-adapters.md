# Language Adapters

Each language implements:

```rust
pub trait LanguageAdapter: Send + Sync {
    fn language_id(&self) -> &'static str;
    fn file_extensions(&self) -> &'static [&'static str];
    fn parse(&self, source: &str, path: &Path) -> Result<Program, FrontendError>;
    fn analyze(&self, source: &str, program: &Program) -> Vec<Diagnostic>;
}
```

## Current adapters

- Rust: `.rs`
- C/C++: `.c`, `.cc`, `.cpp`, `.cxx`, `.h`, `.hpp`
- Python: `.py`, `.pyw`

The current parsers are intentionally lightweight structural frontends
(`crates/pyla-frontend/src/signatures.rs`). All three adapters extract:

- function and method names, with the owning type in `Function::owner`
  (Rust `impl` blocks, C++ classes and `Owner::name` definitions, Python classes);
- parameter names and types, and the return type, mapped to `TypeKind`
  (`rust_type_kind`, `cpp_type_kind`, `python_type_kind`; anything unrecognized
  becomes `Custom` or `Unknown`);
- signatures that span several lines, with the source line range in `location`.

Rust drops `self` receivers; Python drops `self`/`cls` on methods and strips
`*`/`**`. C++ skips declarations ending in `;`, call sites, control-flow
keywords, destructors and operators.

They are not substitutes for rustc, Clang, or Python's full AST. C++ templates,
macros, overload resolution, and dependent types still need a future
Clang-based (or tree-sitter) adapter behind the same trait.

## Adding an adapter

1. Implement `LanguageAdapter`.
2. Register it in `Registry::default`.
3. Add deterministic parsing and diagnostics tests.
4. Add fixtures covering malformed and representative source.
5. Add target validation in `pyla-validate`.
6. Document supported extensions and known semantic limits.
