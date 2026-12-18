# Agent Rules

## Rust Engineering & Style Standards

### 1. Verification Gate (Mandatory Before Finishing)

Run `just check` from the repository root and fix all diagnostics without
silencing them (if `just` is unavailable in the environment, run every command
inside `justfile`'s `check` recipe directly). Use `just fmt` to apply
formatting, and individual recipes like `just lint` or `just test` during
iteration (use `cargo test -p <crate>` or `cargo clippy -p <crate>` directly for
single-crate iteration).

Rules for the gate:

- In multi-crate workspaces, every new or modified member `Cargo.toml` (and the
  root `Cargo.toml` if it defines `[package]`) must include `[lints] workspace =
  true`.
- Never put `#![deny(warnings)]` in source files; keep `-D warnings` in
  `justfile` and CI commands.
- When a lint suppression is genuinely justified, use `#[expect(lint_name,
  reason = "...")]` on the narrowest possible item.
- For conditional compilation (`cfg`) targets where a lint only triggers under
  certain features or OSes, use `#[cfg_attr(<cond>, expect(lint_name, reason =
  "..."))]`. Only fall back to `#[allow(lint_name, reason = "...")]` paired with
  `#[expect(clippy::allow_attributes, reason = "...")]` when `cfg_attr` cannot
  express the condition or on a wrapper module around `include!()`-generated
  code.

### 2. Scope: Library Crates vs. Binary/UI Crates

- **Core / Library crates:** Strict API hygiene, zero hidden I/O (accept
  caller-injected traits or buffers instead), no spawning OS threads, no
  hardcoded async runtime, and no heap allocations on hot paths. Use structured
  error types (manual `Display`/`Error` in zero-dependency crates, or
  `thiserror` if already in the crate's dependencies); never return
  `anyhow`/`eyre` from library APIs.
- **CLI / GUI / Binary crates:** Favor directness over speculative generality.
  Concrete types (`Vec<T>`, structs) and application-level error aggregation
  (`anyhow`/`eyre`) are preferred over generic signatures.

### 3. Ownership, Memory, and Borrowing

- Default to unique ownership and borrowing. Do not reach for `Rc`, `Arc`,
  `RefCell`, or `.clone()` merely to satisfy the borrow checker; justify shared
  ownership or interior mutability in the design.
- Prefer borrowed views in immutable function parameters (`&str`, `&[T]`, `&T`,
  `Option<&T>`).
- Keep zero-copy and hot-path code free of hidden heap allocations; prefer
  caller-provided slices or preallocated buffers.

### 4. Types, Traits, Macros, and Dependencies

- **Newtypes and structs:** Use newtypes (not `type` aliases) at public API
  boundaries and wherever two primitives of the same type could be accidentally
  swapped (units, IDs, indices, durations) or require construction-time
  validation. Do not wrap internal local variables in throwaway newtypes. Prefer
  named struct fields over tuples except for single-field newtypes and tiny
  local bindings.
- **Traits:** Define traits only for generics, `impl`/`dyn Trait` abstraction
  boundaries, test/platform seams, or `*Ext` extension traits. Never create
  single-implementation internal traits (`FooService` + `FooServiceImpl`) solely
  to organize methods; use inherent `impl` blocks. Prefer static dispatch (`T:
  Trait` / `impl Trait`) over `dyn Trait` in libraries unless runtime
  heterogeneity or binary size requires dynamic dispatch.
- **`#[non_exhaustive]`:** Apply only to externally published, semver-stable
  public APIs. Do not add `#[non_exhaustive]` to workspace-internal enums or
  structs; preserve compiler exhaustiveness checking.
- **Macros:** Preference order is plain Rust, then `macro_rules!`, then
  `proc_macro`. Standard `#[derive(...)]` macros are encouraged; custom macros
  are allowed only when functions, traits, generics, or `const` cannot eliminate
  real boilerplate.
- **Dependencies:** Never add a new crate to `Cargo.toml` without explicit
  approval. When adding multi-feature crates (e.g., async runtimes, HTTP,
  serialization, CLI parsers), set `default-features = false` and enable only
  the required features.

### 5. Errors, Panics, and `unsafe`

- Choose failure modes strictly by contract:
  - `Option<T>`: obvious single-cause absence or failure where the function name
    makes the reason unmistakable (lookup miss, `checked_add`). If the failure
    mode is ambiguous, return `Result<T, E>` with a named error type.
  - `Result<T, E>`: recoverable failures where the caller needs context. Prefer
    `Copy` error types in low-level libraries when errors do not need
    heap-allocated context.
  - `panic!` / `assert!`: violated internal invariants and programmer bugs only,
    never malformed external input.
- Never use bare `.unwrap()` outside tests. Do not check `is_some()`/`is_ok()`
  and then `.expect()`; destructure with `if let`, `let ... else`, or `match`.
  When a real program invariant guarantees success, use `.expect("invariant:
  <why this cannot fail>")` rather than silently swallowing failure.
- Give `assert!` meaningful failure context without restating the boolean
  expression.
- Never use `panic::catch_unwind` for normal control flow (permitted only at
  `extern "C"` FFI boundaries to prevent UB), never recover from a poisoned
  `Mutex`, and never use pre-`main` initialization (`ctor`).
- **`unsafe`:** Add `#![forbid(unsafe_code)]` at the crate root of every crate
  that does not require `unsafe`. Where `unsafe` is strictly necessary (FFI,
  SIMD, hardware/kernel I/O, or a benchmark-proven win), isolate it behind a
  minimal safe abstraction. Every `// SAFETY:` comment must cite the exact
  upstream invariant upheld, and every `unsafe fn` / `unsafe trait` must
  document `# Safety`.

### 6. Code Clarity, Visibility, and Scope Discipline

- **Visibility and deletion:** Default to private or `pub(crate)` visibility.
  Delete unused code, obsolete wrappers, and dead shims rather than retaining
  them or suppressing `dead_code`.
- **Change scope:** Do not refactor, rename, or reformat code outside the scope
  of the requested task.
- **Readability:** Keep `use` imports at module top. Add explicit types on
  ambiguous `.into()`, `.parse()`, or complex iterator pipelines (prefer typed
  `let` bindings over turbofish where readable). Break up multi-stage iterator
  chains into named bindings or `for` loops; prefer `for` loops over
  `.for_each()` unless internal iteration is a measured hot-path win.
- **Documentation:** Never write tautological comments that restate the symbol
  name (e.g., `/// Returns the length.`). Document *why*, invariants, `#
  Errors`, `# Panics`, and `# Safety`.

## Project Layout

- `src/lib.rs` exposes the daemon library; `src/main.rs` is the `daemonize`
  CLI. The library performs Unix process and descriptor I/O by contract.
  Preserve its existing unsafe abstractions and published
  `#[non_exhaustive]` API attributes.
- Before changing process behavior, read `docs/SPEC.md` for the numbered
  requirements and `CONTEXT.md` for the domain language. `docs/adr/`
  records platform decisions; `docs/exit-codes.md` defines exit mappings.
- Tests live in `src/` and `tests/`. `just test` uses nextest's `gate`
  profile to isolate process-wide state, followed by doctests. Preserve
  this isolation when changing test commands.
- `just check` also runs the existing dependency, MSRV, cross-platform,
  non-Unix, and no-default-feature checks. `just ci` runs it with a locked
  dependency graph. `just ci-full` retains the container and release tiers.
- `clippy.toml` restricts descriptor creation and library output. Preserve
  those restrictions. Review substantial pre-existing lint failures as
  separate work rather than adding broad suppressions.
