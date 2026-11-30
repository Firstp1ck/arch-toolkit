# Rust Development Rules for AI Agents

## When Creating New Code (Files, Functions, Methods, Enums)
- Always check cyclomatic complexity < 25
- Always check data flow complexity < 25
- Always add rust docs to classes/methods/functions (What, Inputs, Output, Details)
- Always add logical important unit tests
- Always add logical important integration tests

## When Fixing Bugs/Issues
- Check deeply what the issue is
- Create tests that fail for the specific issue
- Run the created tests: it should fail, if not adjust the test
- Solve the issue
- Check if test passes, if not continue trying other solutions

## Always Run After Changes
- cargo fmt --all
- cargo clippy --all-targets --all-features -- -D warnings
- cargo check
- cargo test -- --test-threads=1

## Cargo Clippy Configuration
Check with cargo clippy after adding a new feature and fix clippy errors with the following settings:
```toml
[lints.clippy]
# Enable cognitive complexity lint to catch overly complex functions
cognitive_complexity = "warn"
pedantic = { level = "deny", priority = -1 }
nursery = { level = "deny", priority = -1 }
unwrap_used = "deny"
```

Additional settings in `clippy.toml`:
- `cognitive-complexity-threshold = 25`
- `too-many-lines-threshold = 150`

## Code Quality Requirements

### Pre-commit Checklist
Before completing any task, ensure all of the following pass:
1. **Format code**: `cargo fmt --all` (must produce no changes)
2. **Lint with Clippy**: `cargo clippy --all-targets --all-features -- -D warnings` (must be clean)
3. **Check compilation**: `cargo check` (must compile successfully)
4. **Run tests**: `cargo test -- --test-threads=1` (all tests must pass)
5. **Check complexity**: For new code, verify cyclomatic complexity < 25 and data flow complexity < 25

### Code Documentation Requirements
For all new code (functions, methods, structs, enums):
- **Always add Rust documentation comments** with the following format:
  ```rust
  /// What: Brief description of what the function does.
  ///
  /// Inputs:
  /// - `param1`: Description of parameter 1
  /// - `param2`: Description of parameter 2
  ///
  /// Output:
  /// - Description of return value or side effects
  ///
  /// Details:
  /// - Additional context, edge cases, or important notes
  pub fn example_function(param1: Type1, param2: Type2) -> Result<Type3> {
      // implementation
  }
  ```
- Documentation must include: **What**, **Inputs**, **Output**, and **Details** sections

### Testing Requirements

**For bug fixes:**
1. Create failing tests first that reproduce the issue
2. Fix the bug
3. Verify tests pass
4. Add additional tests for edge cases if applicable

**For new features:**
1. Add unit tests for new functions/methods
2. Add integration tests for new workflows
3. Test error cases and edge conditions
4. Ensure tests are meaningful and cover the functionality

**Test guidelines:**
- Tests must be deterministic and not rely on external state
- Use `--dry-run` in tests that would modify the system
- Tests must be run with `--test-threads=1` to avoid race conditions

## Public API Stability (Library Crate)
This crate is published on crates.io and consumed by Pacsea and other downstream projects. Treat every `pub` item reachable from the crate root (including `prelude` re-exports, public struct fields, enum variants, trait methods, feature flags, and `serde` formats of public types) as a contract.

- **Never break a current public API.** Do not remove, rename, or change the signature, return type, trait bounds, field set, variant set, or observable behavior of any public item. This applies under every feature flag.
- **Add, don't change.** When behavior must change, add a new item (e.g. `fetch_x_with_limits`, a builder method, a new `*Options` struct) and keep the old one working, ideally by delegating to the new implementation.
- **Deprecate the old API once the replacement exists.** Mark it with `#[deprecated(since = "<next version>", note = "use `path::to::new_api` instead; <short reason>")]`. The `note` must name the replacement so the warning is actionable.
- **Downstream users must be warned at build time.** `#[deprecated]` makes rustc emit a warning in every crate that uses the item when it is compiled; this is the required notification mechanism. It fires for calls through the original path, through `lib.rs`/`prelude` re-exports and through glob imports, and `#[allow(deprecated)]` inside this crate does not suppress it downstream. Do not hide it: never add `#[allow(deprecated)]` in public macros or inline/generic code that expands in the caller. Inside this crate, use `#[allow(deprecated)]` only on the narrow internal call sites, tests and examples that must keep exercising the old API (they warn and fail `clippy -D warnings` otherwise).
- **Doctests do not warn on deprecated items**, even with `RUSTDOCFLAGS=-D warnings`. When deprecating, update every rustdoc example that uses the old item.
- **Deprecated struct fields are silent for callers that use `..Default::default()`.** When deprecating a field, also deprecate or document the constructor path, and describe the change in `CHANGELOG.md`; do not rely on the warning alone.
- **Expect deprecations to fail strict downstream lints.** Pacsea runs `cargo clippy ... -- -D warnings`, so a deprecation becomes an error there once Pacsea bumps its pinned version. Ship the replacement in the same release as the deprecation, and put a one-line migration hint (old call → new call) in `CHANGELOG.md`.
- **Re-exports:** deprecate the original item and keep its re-exports until removal. A named `pub use` of a deprecated item warns inside this crate and fails `clippy -D warnings`, so put `#[allow(deprecated)]` on that `pub use` line only; downstream callers are still warned.
- **Removal happens only in a major (or 0.x minor) release** after at least one release in which the item was deprecated, and is listed under a "Removed" heading in `CHANGELOG.md`.
- **New public types:** use `#[non_exhaustive]` on structs and enums that are likely to grow, and provide constructors or builders so adding fields later is not breaking.
- **Record every deprecation** in `CHANGELOG.md` under "Deprecated" with the replacement, and in the PR file under `dev/PR/`.
- **Verify before finishing:** for any change touching public items, run `cargo semver-checks check-release` when available (install with `cargo install cargo-semver-checks`), and check the change compiles for every feature combination you touched (`--no-default-features`, each feature alone, `--all-features`). If semver-checks reports a major change, rework the change into an additive one plus deprecation.

## Code Style Conventions
- **Language**: Rust (edition 2024)
- **Naming**: Clear, descriptive names. Favor clarity over brevity.
- **Error handling**: Use `Result` types. Never use `unwrap()` or `expect()` in non-test code.
- **Early returns**: Prefer early returns over deep nesting.
- **Logging**: Use `tracing` for diagnostics. Avoid noisy logs at info level.

## Platform Behavior Requirements

### Dry-run Support
- All commands that modify the system MUST respect the `--dry-run` flag
- When implementing new features that execute system commands, always check for `--dry-run` flag first
- In dry-run mode, simulate the operation without actually executing it

### Graceful Degradation
- Code MUST degrade gracefully if `pacman`/`paru`/`yay` are unavailable
- Never assume these tools are always present
- Provide clear, actionable error messages when tools are missing

### Error Messages
- Always provide clear, actionable error messages
- Error messages should help users understand what went wrong and how to fix it

## Configuration Updates
If you add or change config keys:
- Update `config/settings.conf`, `config/theme.conf`, or `config/keybinds.conf` examples
- Ensure backward compatibility when possible
- Do NOT update wiki pages or README unless explicitly asked (see General Rules)

## UX Guidelines
- **Keyboard-first**: Design for minimal keystrokes, Vim-friendly navigation
- **Help overlay**: If shortcuts change, update help overlay
- **Keybind consistency**: Maintain consistency with existing keybind patterns

## Documentation Updates
- **Do NOT create or update *.md files, unless explicitly asked**
- **Do NOT update wiki pages, unless explicitly asked**
- **Do NOT update README, unless explicitly asked**
- Focus on code implementation and inline documentation (rustdoc comments)

## Pull Request File Management
- **PR file location**: PR files are stored in `dev/PR/` directory
- **PR file template**: Use `.github/PULL_REQUEST_TEMPLATE.md` as the template when creating new PR files
- **Creating PR files**:
  - If no PR file exists in `dev/PR/` for the current branch, create one based on the template
  - Name the file following the pattern `PR_<branch-name>.md` or `PR_<description>.md`
  - Fill in all relevant sections from the template
- **Updating PR files**:
  - If a PR file already exists, **always update it** when changes are made to the codebase
  - Document changes relative to the main branch only (not intermediate changes within the current branch)
  - When a change is reversed, **remove it from the PR file** (do not document reversals)
  - Keep the PR file synchronized with the actual state of changes in the branch
- **Change documentation**:
  - Only document changes that differ from the main branch
  - Do not document intermediate iterations or changes that were later reverted
  - Focus on the final state of changes that will be merged

## Complexity Thresholds
- **Cyclomatic complexity**: Must be < 25 for all new functions
- **Data flow complexity**: Must be < 25 for all new functions
- **Function length**: Should not exceed 150 lines (too-many-lines-threshold)

## General Rules
- Do not create *.md files, unless explicitly asked
- Do not update wiki pages, unless explicitly asked
- Do not update README, unless explicitly asked
- Focus on code quality, tests, and inline documentation
- All changes must respect `--dry-run` flag
- All changes must degrade gracefully if system tools are unavailable
