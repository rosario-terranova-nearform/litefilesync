# litefilesync Tasks

This directory contains 40 standalone implementation tasks for the first version of `litefilesync`. Every task is written in English and stored in its own Markdown file.

## Conventions

- Each task has a stable ID, one checkbox, explicit dependencies, a deliverable and acceptance criteria.
- Mark a task complete only when its deliverable and acceptance criteria are satisfied.
- Follow the dependency declared in each task file.
- Every completed task must leave the workspace buildable and tested.
- Small refactors may be included when required by a task, but unrelated features are out of scope.

## Task index

| Task | Title | Status |
|---|---|---|
| [LFS-001](LFS-001.md) | Initialize the Cargo workspace | Complete |
| [LFS-002](LFS-002.md) | Define entry, path and scan issue types | Not started |
| [LFS-003](LFS-003.md) | Implement root validation and recursive scanning | Not started |
| [LFS-004](LFS-004.md) | Implement size and mtime comparison | Not started |
| [LFS-005](LFS-005.md) | Add optional BLAKE3 comparison | Not started |
| [LFS-006](LFS-006.md) | Implement case sensitivity policies | Not started |
| [LFS-007](LFS-007.md) | Add the `compare` CLI command | Not started |
| [LFS-008](LFS-008.md) | Add scan and comparison integration tests | Not started |
| [LFS-009](LFS-009.md) | Establish CI and verify scanning and comparison | Not started |
| [LFS-010](LFS-010.md) | Define plan, action and safety types | Not started |
| [LFS-011](LFS-011.md) | Implement automatic plan generation | Not started |
| [LFS-012](LFS-012.md) | Implement validated action editing and approval | Not started |
| [LFS-013](LFS-013.md) | Implement data protection backends | Not started |
| [LFS-014](LFS-014.md) | Implement atomic copy and stale snapshot validation | Not started |
| [LFS-015](LFS-015.md) | Implement safe deletion and directory handling | Not started |
| [LFS-016](LFS-016.md) | Implement ordered, cancellable execution | Not started |
| [LFS-017](LFS-017.md) | Add `sync`, confirmation and `--dry-run` | Not started |
| [LFS-018](LFS-018.md) | Add execution and safety integration tests | Not started |
| [LFS-019](LFS-019.md) | Document synchronization safety and verify execution | Not started |
| [LFS-020](LFS-020.md) | Add the TUI application and worker architecture | Not started |
| [LFS-021](LFS-021.md) | Implement the virtualized two-panel comparison list | Not started |
| [LFS-022](LFS-022.md) | Add navigation, view filtering and status totals | Not started |
| [LFS-023](LFS-023.md) | Add rescanning and scan progress views | Not started |
| [LFS-024](LFS-024.md) | Add large-tree and application-state tests | Not started |
| [LFS-025](LFS-025.md) | Document read-only TUI controls | Not started |
| [LFS-026](LFS-026.md) | Implement per-row action editing | Not started |
| [LFS-027](LFS-027.md) | Add mode changes and override-aware recomparison | Not started |
| [LFS-028](LFS-028.md) | Implement the synchronization confirmation dialog | Not started |
| [LFS-029](LFS-029.md) | Execute approved plans on a background worker | Not started |
| [LFS-030](LFS-030.md) | Add completion summaries and error review | Not started |
| [LFS-031](LFS-031.md) | Add TUI action and execution tests | Not started |
| [LFS-032](LFS-032.md) | Document interactive synchronization workflows | Not started |
| [LFS-033](LFS-033.md) | Implement ordered gitignore-style filter rules | Not started |
| [LFS-034](LFS-034.md) | Integrate filters with scanning, planning and CLI options | Not started |
| [LFS-035](LFS-035.md) | Add filter integration and edge-case tests | Not started |
| [LFS-036](LFS-036.md) | Implement the TOML profile schema and storage | Not started |
| [LFS-037](LFS-037.md) | Add profile CLI workflows and precedence | Not started |
| [LFS-038](LFS-038.md) | Add profile and configuration tests | Not started |
| [LFS-039](LFS-039.md) | Complete user and contributor documentation | Not started |
| [LFS-040](LFS-040.md) | Run the final version 1 quality gate | Not started |

## Global invariants

These rules apply to every task, including tasks that do not explicitly repeat them:

- Do not use or consult FreeFileSync source code.
- Keep `litefilesync-core` independent from CLI and TUI dependencies.
- Scanning, comparison and planning must not modify the synchronized trees.
- Execution requires an `ApprovedPlan`. `--dry-run` must never create one or call the executor.
- Structural scan or hash errors block planning and all synchronized-tree modifications.
- Never follow internal symlinks in version 1.
- Never automatically ignore hidden files, `.git`, `.gitignore` or other implicit patterns.
- Copy through a unique temporary file in the destination directory, then rename.
- Protect both deleted and replaced user data through versioning or the system trash.
- Never fall back to permanent deletion when the selected protection mechanism fails.
- Permanent deletion is an explicit per-run opt-in and cannot be stored in a profile.
- Validate source and destination snapshots before destructive operations.
- Continue independent per-file execution errors, but never claim global transactional rollback.
- Keep rendering proportional to the viewport and streaming proportional to a fixed buffer, not file size.
- Code, comments, project documentation and commit messages are written in English.

## Required verification commands

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The GitHub Actions matrix must pass on Linux, macOS and Windows. Tests that depend on platform privileges or desktop services must be explicitly conditional rather than silently weakened.

## Final version 1 scope

Included:

- Local directory trees only.
- Mirror and update modes.
- Size plus mtime comparison, with optional BLAKE3 hashing.
- Manual per-row actions, including ad hoc opposite-direction copies.
- Versioning, trash and explicitly requested permanent deletion.
- CLI and virtualized ratatui TUI.
- Explicit gitignore-style filters and versioned TOML profiles.

Excluded:

- Remote storage.
- Stateful bidirectional synchronization.
- Rename detection.
- Ownership, ACL, xattr, alternate data stream and hard-link preservation.
- Automatic conflict resolution.
- Global rollback or automatic crash recovery.
