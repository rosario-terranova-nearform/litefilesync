# AGENTS.md

## Required reading

Read [`README.md`](README.md) before changing the project. It is the authoritative description of the intended user-facing behavior, including the comparison rules, action matrices, safety guarantees, CLI, TUI, filters and profiles.

This file contains only agent workflow and engineering guidance. Avoid duplicating behavioral tables or lengthy specifications from the README; link to the relevant README section instead.

## Project status

`LFS-001` through `LFS-030` are complete. The workspace includes scanning and comparison, the `compare` and `sync` CLI commands, automatic and editable plans, explicit approval, ordered cancellable execution, and approval-gated protection, copy and deletion primitives. The interactive TUI provides a virtualized comparison list, validated action editing, override-aware mode changes and rescanning, explicit synchronization confirmation, background execution with controlled cancellation, and retained completion and error reviews. Additional TUI action/execution tests and final interactive workflow documentation remain separate tasks.

Do not claim that user-facing commands or features work until the relevant implementation exists. `LFS-031` is the next implementation task.

## Project constraints

- `litefilesync` compares and synchronizes two local directory trees through a Rust CLI and a `ratatui` TUI.
- It is an independent clean-room implementation. Do not use, fetch, inspect or consult FreeFileSync source code.
- Write code, comments, documentation and commit messages in English.
- Use `MIT OR Apache-2.0` in Cargo metadata, with `LICENSE-MIT` and `LICENSE-APACHE` as the intended license files.
- Do not implement features explicitly excluded from version 1 in the [README](README.md#non-goals-for-version-1).

## Task workflow

Implementation is divided into 40 standalone English tasks under [`docs/tasks`](docs/tasks/README.md).

1. Read the flat task index and the selected `LFS-NNN.md` file.
2. Read the README sections relevant to that task.
3. Verify that the dependency declared in the task is complete.
4. Implement only the task and closely related prerequisites.
5. Add or update the tests required by its acceptance criteria.
6. Run the required verification commands once the workspace exists.
7. Only after all acceptance criteria pass, update the task checkbox, its status and its status in the flat index.

Keep task IDs stable, retain one task per Markdown file and do not reintroduce grouped task categories.

## Workspace and module guidance

The intended architecture is documented in [Architecture](README.md#architecture).

Keep the dependency direction one-way:

```text
litefilesync -> litefilesync-core
```

- `litefilesync-core` owns filesystem and synchronization logic.
- `litefilesync` owns CLI, output, profiles and TUI code.
- The core must not depend on `clap`, `anyhow`, `ratatui` or `crossterm`.
- Use `thiserror` for library errors and `anyhow` at the binary boundary.
- Keep plan invariants behind validated methods rather than exposing unrestricted mutation.

When creating or moving modules, update the architecture documentation instead of maintaining a second full repository tree here.

## Non-negotiable safety guardrails

The complete rationale and detailed behavior live in [Data safety](README.md#data-safety). During implementation, never bypass these constraints:

- Scanning, comparison and planning must not modify either synchronized tree.
- Execute only an `ApprovedPlan`. Dry runs must not create one, call the executor or create filesystem artifacts.
- Structural scan or hash errors block all synchronized-tree modifications.
- Internal symlinks are never followed, and no hidden-file or Git ignore rules are applied implicitly.
- Copy through a unique `create_new` temporary file in the destination directory, flush it and then rename it.
- Protect deleted and replaced data with versioning or the system trash. Never fall back to permanent deletion after a protection failure.
- Permanent deletion requires explicit per-run approval and cannot be persisted in a profile.
- Revalidate source and destination snapshots before destructive operations and skip unexpected changes.
- Cancellation must not interrupt a rename. Do not automatically clean up preexisting crash-leftover files.
- Do not claim global rollback, a single atomic backup-and-replace transaction or absolute protection against concurrent writers.

If an implementation choice weakens these rules, stop and request clarification rather than silently changing the contract.

## Behavioral references

Treat these README sections as normative references when implementing the corresponding modules:

| Area | Reference |
|---|---|
| Core types and ownership | [Core model](README.md#core-model) |
| Metadata, hash, symlink and case comparison | [Comparison semantics](README.md#comparison-semantics) |
| Automatic mirror and update actions | [Synchronization modes](README.md#synchronization-modes) |
| Legal user overrides | [Manual action overrides](README.md#manual-action-overrides) |
| Approval, stale checks, backups and execution order | [Data safety](README.md#data-safety) |
| Preserved and ignored metadata | [Metadata scope](README.md#metadata-scope) |
| CLI syntax and output | [Synchronization CLI and planned workflows](README.md#synchronization-cli-and-planned-workflows) |
| TUI keys and interaction | [Interactive TUI](README.md#interactive-tui) |
| Persistent filter semantics | [Filters](README.md#filters) |
| TOML schema and option precedence | [Profiles](README.md#profiles) |
| Process result behavior | [Exit codes](README.md#exit-codes) |
| Virtualization, workers and streaming | [Performance and scale](README.md#performance-and-scale) |

Do not replace these contracts with assumptions based on other synchronization tools.

## Testing and verification

Follow the [Development](README.md#development) section for the complete test matrix. In particular:

- Use real temporary directory trees for filesystem integration tests.
- Make privilege- and platform-dependent tests explicitly conditional.
- Use versioning for destructive tests rather than requiring a desktop trash service.
- Keep race and modification tests deterministic, with hooks inaccessible through normal production CLI input.
- Test large-list virtualization with at least 500,000 synthetic rows, without fragile wall-clock assertions.

After `LFS-001` creates the workspace, run:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

GitHub Actions must run these checks with stable Rust on Linux, macOS and Windows. Before the workspace exists, validate documentation changes through task counts, links and consistency checks instead of claiming Rust checks were run.

## Documentation maintenance

- Update `README.md` when intended user-facing behavior or project structure changes.
- Update the relevant standalone task when its deliverable or acceptance criteria change.
- Update this file only for agent workflow, engineering conventions, verification or documentation-maintenance changes.
- Keep the README, this file and the affected tasks consistent, but avoid repeating the full specification across them.
