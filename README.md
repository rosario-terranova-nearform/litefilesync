# litefilesync

`litefilesync` is an open source Rust tool for comparing and synchronizing two local directory trees. It provides both a scriptable CLI and a terminal user interface built with `ratatui` and `crossterm`.

Its workflow is inspired by the compare, review and synchronize workflow popularized by FreeFileSync, but `litefilesync` is an independent, clean-room implementation. FreeFileSync source code is neither used nor consulted.

## Project status

Version 1 is feature complete. The workspace provides recursive non-destructive scanning, size-and-mtime comparison, optional streamed BLAKE3 comparison, case-sensitivity policies, ordered gitignore-style filters, mirror and update planning with validated overrides, explicit approval, protected atomic execution, the `compare`, `sync` and `profile save` commands, the interactive TUI, and versioned TOML profiles. This README describes the implemented behavior.

Implementation is tracked through 40 standalone English tasks in [`docs/tasks`](docs/tasks/README.md).

## Installation and building

`litefilesync` is built from source with a stable Rust toolchain.

```sh
cargo build --release          # binary at target/release/litefilesync
cargo install --path crates/litefilesync
cargo test --workspace
```

## Goals

Version 1 is designed to provide:

- Recursive comparison of two local directory trees.
- Mirror and update synchronization modes.
- Fast comparison by size and modification time.
- Optional content comparison with BLAKE3.
- A reviewable and editable action plan.
- Atomic temporary-file copies and protection of replaced or deleted data.
- A responsive, virtualized two-panel TUI.
- Script and cron-friendly CLI behavior with meaningful exit codes.
- Explicit gitignore-style filters.
- Versioned TOML profiles.
- Integration tests and CI on Linux, macOS and Windows.

## Non-goals for version 1

The following features are intentionally excluded:

- Remote storage or network protocols.
- Stateful bidirectional synchronization.
- Rename detection.
- Automatic conflict resolution.
- Ownership, ACL, extended attribute and alternate data stream preservation.
- Hard-link relationship or sparse-file layout preservation.
- Global transaction rollback.
- Automatic crash recovery.
- Automatic pruning of versioned backups.

The core types leave room for future synchronization modes and additional operations, but these features must not be implemented as part of version 1.

## Architecture

The Cargo workspace contains two packages. The module layout is:

```text
litefilesync/
├── Cargo.toml
├── README.md
├── AGENTS.md
├── LICENSE-MIT
├── LICENSE-APACHE
├── docs/
│   └── tasks/
└── crates/
    ├── litefilesync-core/
    │   └── src/
    │       ├── lib.rs
    │       ├── entry.rs
    │       ├── error.rs
    │       ├── scan.rs
    │       ├── case.rs
    │       ├── compare.rs
    │       ├── plan.rs
    │       ├── execute.rs
    │       └── filter.rs
    └── litefilesync/
        └── src/
            ├── main.rs
            ├── cli.rs
            ├── output.rs
            ├── config.rs
            └── tui/
```

### `litefilesync-core`

The library contains all filesystem and synchronization logic. It has no dependency on the CLI or TUI.

- `entry`: relative paths, entry kinds and observed filesystem snapshots.
- `scan`: root validation, recursive traversal, progress and scan issues.
- `case`: read-only case-sensitivity detection and lossless case-matching keys.
- `compare`: path matching, metadata comparison, hashing and differences.
- `plan`: automatic actions, validated overrides, derived directory actions, cached summaries and explicit approval.
- `execute`: approval-gated ordered execution, stale checks, streaming copies, protection backends, deletion, cancellation cleanup, execution reports and coalesced worker progress.
- `filter`: ordered, explicit gitignore-style rules.

The core uses `thiserror` for structured errors.

### `litefilesync`

The binary package contains:

- `clap` argument parsing and command dispatch.
- Human-readable comparison and plan output.
- Exit-code handling.
- TOML profile loading, saving and `CLI > profile > default` resolution (`config.rs`).
- The `ratatui` and `crossterm` terminal interface.
- Worker management for nonblocking scans and execution.

The binary uses `anyhow` for top-level error context.

## Workflow

The intended workflow is deliberately explicit:

1. **Scan** both roots without following internal symlinks.
2. **Compare** the observed snapshots.
3. **Plan** the actions required by the selected mode.
4. **Review** the differences, proposed actions, totals and warnings.
5. **Edit** individual actions when needed.
6. **Confirm** the complete plan, or preauthorize it explicitly with `--yes`.
7. **Execute** sequentially with progress, cancellation and per-file error collection.

Scanning, comparison and planning do not modify either synchronized tree.

## Core model

The main types are:

- `RelativePath`: a validated path relative to one root, without assuming UTF-8.
- `Entry`: path, kind, size, mtime, optional symlink target, optional content hash and portable permissions.
- `Diff`: `LeftOnly`, `RightOnly`, `NewerLeft`, `NewerRight`, `Equal`, `Conflict` or a row-level `StructuralConflict` for unsafe case associations.
- `Action`: `CopyToRight`, `CopyToLeft`, `DeleteLeft`, `DeleteRight` or `Skip`.
- `Plan`: the comparison, actions, mode, safety policy and cached summary.
- `ApprovedPlan`: an immutable execution boundary created only through explicit approval.
- `ExecuteReport`: completed, skipped, cancelled and failed actions with per-file errors.

The executor accepts only an `ApprovedPlan`. This does not prove that a person read the plan, but it makes accidental execution without an approval step harder to introduce in code.

## Comparison semantics

### Metadata comparison

The default comparison uses file kind, size and mtime. The default mtime tolerance is 2 seconds and is configurable.

| Condition | Result |
|---|---|
| Entry exists only on the left | `LeftOnly` |
| Entry exists only on the right | `RightOnly` |
| Same file size and mtimes within tolerance | `Equal` |
| Mtimes differ beyond tolerance | `NewerLeft` or `NewerRight` |
| Sizes differ but mtimes are within tolerance | `Conflict` |
| Entry kinds differ | `Conflict` |

A newer timestamp determines direction regardless of file size.

### Hash comparison

With `--hash`, every regular file present on both sides is hashed with BLAKE3, including pairs whose metadata already match. Hashing is streamed rather than loading whole files into memory.

| Condition | Result |
|---|---|
| Hashes match | `Equal`, even if mtimes differ |
| Hashes differ and one mtime is newer beyond tolerance | `NewerLeft` or `NewerRight` |
| Hashes differ and mtimes are within tolerance | `Conflict` |

Hash read failures are structural comparison issues and prevent synchronization.

### Directories and symlinks

- Directories are compared by existence and kind.
- Empty directories are synchronized.
- Directory mtime and permissions are not synchronized.
- Symlinks are compared by kind and link target, not by the referent contents.
- Copying a symlink recreates the link.
- Deleting a symlink affects only the link.
- Dangling symlinks are supported where the platform permits them.
- Internal symlinks are never followed in version 1.
- FIFOs, sockets, devices and other special files are reported and never copied or deleted.

### Case sensitivity

The path policy can be `auto`, `sensitive` or `insensitive`.

- `sensitive` treats case-distinct paths as different entries.
- `insensitive` associates paths case-insensitively and detects collisions.
- `auto` uses read-only filesystem information where reliable, including macOS volume queries and Windows directory queries.
- `auto` never creates probe files.
- Platforms without a reliable query, including Linux currently, use the conservative unknown behavior.
- If case sensitivity is unknown, case-only pairs become structural conflicts instead of triggering a destructive guess.
- If either side is known to be case-insensitive, matching is case-insensitive.
- Case-only spelling differences are not treated as renames.
- Unicode normalization is not applied implicitly.

The left and right entries retain their own path spellings. A copy toward an existing case-insensitive match uses the actual destination spelling, including the spelling of paired ancestor directories. Copies and deletions beneath a directory with an unresolved structural case conflict are skipped.

## Synchronization modes

The automatic plan follows this matrix:

| Difference | Mirror | Update |
|---|---|---|
| `LeftOnly` | `CopyToRight` | `CopyToRight` |
| `RightOnly` | `DeleteRight` | `Skip` |
| `NewerLeft` | `CopyToRight` | `CopyToRight` |
| `NewerRight` | `CopyToRight` | `Skip` |
| `Conflict` | `Skip` | `Skip` |
| `Equal` | `Skip` | `Skip` |

Mirror is strict. It can overwrite a newer destination file, but the old destination is protected by the selected deletion policy and the operation still requires plan approval.

Update copies only left-side new or newer entries. Right-only and newer-right entries are intentional skips and do not make an update synchronization incomplete.

## Manual action overrides

The TUI permits explicit per-row overrides:

| Row type | Available actions |
|---|---|
| Both sides present, including `Equal` and ordinary `Conflict` | `CopyToRight`, `CopyToLeft`, `Skip` |
| `LeftOnly` | `CopyToRight`, `DeleteLeft`, `Skip` |
| `RightOnly` | `CopyToLeft`, `DeleteRight`, `Skip` |

Additional rules:

- `DeleteBoth` is not supported.
- Ordinary conflicts start as `Skip`, but can be forced in either copy direction.
- Case collisions and other multi-entry structural conflicts cannot be forced.
- Every override is visibly marked and included in confirmation totals.
- Files, symlinks and empty directories have editable actions.
- Nonempty-directory actions are derived from their descendants.
- Required parent directories are created implicitly by the executor.

Manual opposite-direction copies allow ad hoc bidirectional behavior without introducing a state database or a full bidirectional synchronization algorithm.

## Data safety

### Approval and dry runs

- No synchronized-tree modification occurs before plan approval.
- Interactive confirmation defaults to no.
- `--dry-run` prints the plan without constructing an approved plan or calling the executor.
- `--dry-run` creates no temporary files or backup directories.
- Noninteractive execution requires `--yes`.
- `--yes` is an explicit preauthorization for automation. The plan is still printed first.
- A noninteractive invocation without `--yes` exits before modifying the trees.

### Copy and replacement

Copies use this sequence:

1. Revalidate source and destination snapshots.
2. Create a unique temporary file with `create_new` in the destination directory.
3. Stream the source into the temporary file.
4. Verify byte counts and source stability.
5. Preserve file mtime and portable permissions.
6. Flush the temporary file with `sync_all`.
7. Protect any existing destination according to the selected policy.
8. Rename the temporary file into place.

Directory synchronization is performed where supported and otherwise documented as best effort.

The final rename is atomic with respect to filesystem visibility. It is not a guarantee of power-loss durability. Temporary file contents are flushed with `sync_all`, but directory flushing and metadata durability remain platform-dependent best effort. A sudden power loss can therefore require filesystem-level recovery even after a successful rename.

The complete backup-and-replacement sequence is not a single cross-platform atomic transaction. If replacement fails after protecting the old destination, restoration is attempted and restoration failure is reported as severe. There is no global rollback.

### Concurrent changes

Before a destructive action, source and destination are compared with their snapshots in the plan.

- A changed source is skipped.
- A changed destination is skipped.
- A destination expected to be absent but now present is skipped.
- A deletion target is revalidated immediately before deletion.
- A directory must still be empty before it is deleted.
- With hashing enabled, the hash calculated during copying is compared with the scan hash.

Without hashing, changes that preserve both size and mtime can escape detection. Protection against external writers is best-effort, not an absolute race-free guarantee.

### Versioning, trash and permanent deletion

Versioning is the default protection mechanism because it is deterministic and works in headless environments. The default layout is:

```text
<parent-of-target-root>/
  <target-root-name>.litefilesync-backup/
    <UTC-timestamp>-<pid>/
      <original-relative-path>
```

Each root has its own versioning location, optionally overridden by configuration. Backup directories must be outside and non-overlapping with both synchronized roots.

Both deleted data and replaced destination data are protected. Versioned data is never pruned automatically.

The system trash is available as an alternative through the `trash` crate. If trash or versioning fails, the operation is skipped or rolled back where possible. There is no automatic fallback to permanent deletion.

Permanent deletion requires a separate per-run opt-in and an explicit confirmation. It cannot be saved in a profile.

### Execution order and failures

Execution is sequential:

1. Validate the complete plan.
2. Create required directories.
3. Copy and replace files and symlinks.
4. Delete files and symlinks.
5. Delete directories from deepest to shallowest.

All copies precede explicit deletions. Independent errors do not stop unrelated actions. Descendants are skipped when required parent creation fails.

Cancellation stops new actions and finishes or cleans up the active action without interrupting a rename. There is no global rollback.

After a crash, preexisting temporary files are never removed automatically at startup. They appear as ordinary entries in the next scan, so any deletion still requires review and approval.

## Metadata scope

When a file is copied or replaced, version 1 preserves:

- File contents.
- File mtime.
- Portable permission information, including Unix executable bits and read-only state where supported.

Differences only in metadata on otherwise equal files do not trigger automatic actions.

Version 1 does not preserve ownership, ACLs, extended attributes, alternate data streams, hard-link relationships, sparse-file layout or directory metadata.

## Compare CLI

The `compare` subcommand is implemented and performs no writes to either synchronized tree:

```sh
litefilesync compare <left> <right>
litefilesync compare <left> <right> --hash
litefilesync compare <left> <right> --mtime-tolerance-ms 2000
litefilesync compare <left> <right> --case sensitive
```

`--mtime-tolerance` is an alias for `--mtime-tolerance-ms`, and `--case-sensitivity` is an alias for `--case`. The case policy can be `auto`, `sensitive` or `insensitive`. The default tolerance is 2,000 milliseconds and the default case policy is `auto`.

Output contains every non-equal difference and every scan or comparison issue in stable relative-path order. Paired rows include both actual path spellings. Native non-UTF-8 values, control characters and literal escape prefixes are escaped so distinct names remain distinguishable. A summary reports differences, issues and structural issues. See [Exit codes](#exit-codes) for the complete contract: no differences returns `0`, differences return `1`, `clap` usage errors return `2`, fatal or structural scan/hash failures return `3` (even when differences exist), and Ctrl-C returns `130`.

Special files are reported but never copied or deleted. Internal symlinks are not followed. When automatic case detection is unavailable, ambiguous case-only pairs are conflicts rather than potential copies or deletions. The command never constructs a synchronization plan or modifies either tree.

## Synchronization CLI

The `clap` help output (`litefilesync --help`, `litefilesync sync --help`) is the authoritative option reference.

```sh
# Open the TUI, using update mode by default
litefilesync <left> <right>

# Open the TUI in mirror mode
litefilesync <left> <right> --mode mirror

# Select trash protection or explicit permanent deletion before opening the TUI
litefilesync <left> <right> --deletion-policy trash
litefilesync <left> <right> --permanent-deletion

# Override the default per-root versioning destinations
litefilesync <left> <right> \
  --left-versioning-path /absolute/backups/left \
  --right-versioning-path /absolute/backups/right

# Print differences and exit
litefilesync compare <left> <right>

# Compare content with BLAKE3
litefilesync compare <left> <right> --hash

# Preview a mirror plan
litefilesync sync <left> <right> --mode mirror --dry-run

# Run update synchronization with interactive confirmation
litefilesync sync <left> <right> --mode update

# Preauthorize a protected plan for scripts or cron
litefilesync sync <left> <right> --mode mirror --yes

# Permanently delete without backups, requiring both explicit options
litefilesync sync <left> <right> --mode mirror --yes \
  --permanent-deletion --confirm-permanent-deletion DELETE

# Exclude build output but keep one file, using repeated ordered rules
litefilesync sync <left> <right> --mode update --dry-run \
  --filter 'target/' --filter '!target/keep.txt'

# Load roots and options from a profile
litefilesync --profile work
litefilesync compare --profile work
litefilesync sync --profile work --yes

# Save or replace a profile explicitly
litefilesync profile save work <left> <right> --mode update --filter '*.tmp'
litefilesync profile save work <left> <right> --mode mirror --force
```

For positional roots, `sync --mode` is required. A profile can supply the mode; `sync --profile` without a stored or CLI mode fails before scanning. Combining `--profile` with positional roots is a usage error.

Shared options for `compare`, `sync`, the TUI and `profile save`: `--hash` (and `--no-hash` to override a profile), `--mtime-tolerance-ms`, `--case auto|sensitive|insensitive`, `--filter <PATTERN>` and `--filter-file <PATH>` (both repeatable), `--deletion-policy versioning|trash`, `--left-versioning-path` and `--right-versioning-path`. `sync` and the TUI additionally accept `--permanent-deletion`; `sync` also accepts `--dry-run`, `--yes` and `--confirm-permanent-deletion DELETE`. Versioning paths must be absolute. The default deletion policy is versioning. `--permanent-deletion`, `--yes` and `--confirm-permanent-deletion` are not accepted by `profile save`.

Without `--dry-run` or `--yes`, confirmation requires an interactive stdin and stderr. Empty or unrecognized answers decline. Noninteractive execution without `--yes` exits with code `5` before approval or filesystem changes. Permanent deletion uses the separate `--permanent-deletion` opt-in. Interactive use additionally prompts for the exact token `DELETE`; noninteractive use requires `--confirm-permanent-deletion DELETE` even when `--yes` is present. Permanent deletion cannot be stored in a profile.

### Cron and scripts

`--yes` preauthorizes the plan that is printed first, so use it only with protected deletion and review the log. Prefer versioning, keep `--mode update` unless a strict mirror is intended, and check the exit code (see [Exit codes](#exit-codes)).

```sh
# Nightly update of a saved profile; backups are kept beside the target root
0 2 * * * /usr/local/bin/litefilesync sync --profile nightly --yes >> "$HOME/litefilesync.log" 2>&1
```

Backups are never pruned automatically, so schedule your own retention review.

### CLI output

- `compare` prints every non-equal difference and every structural issue in stable relative-path order.
- `sync` prints every non-skip action, unresolved conflicts and a summary before confirmation.
- Intentional mode-based skips are counted but not printed individually by default.
- JSON output is not included in version 1.

## Interactive TUI

Open the TUI with two local directory roots. Update mode is the default; mirror mode changes the proposed actions shown in the review list.

```sh
litefilesync <left> <right>
litefilesync <left> <right> --mode mirror
```

Scanning, cancellable comparison and unapproved planning run on a background worker. Editing calls the core's validated `Plan::set_action` API, and cached totals update immediately. Mode changes rebuild proposed actions from the existing comparison without rescanning. Any mode change, fresh comparison or quit that would discard overrides requires confirmation. Fresh comparison after execution also requires confirmation before retained results are discarded.

Pressing `s` opens a risk summary containing both roots, mode, deletion policy, copy and byte totals in both directions, replacements, deletions, conflicts, skips, overrides and versioning destinations when applicable. No is the default. Only `y` approves an ordinary plan; `n`, `Esc` or `Enter` cancels without changing it. Permanent deletion can only be selected at startup with `--permanent-deletion` and additionally requires typing the exact uppercase token `DELETE` before `y`. Structural scan or hash issues make synchronization unavailable.

Approved execution runs sequentially on a separate background worker with coalesced phase, path, action-count and copied-byte progress. Editing, mode changes, new execution and rescanning are locked while it runs. Confirmed `q` and immediate `Ctrl-C` request cooperative cancellation and wait for active-action cleanup and worker termination before terminal restoration. No new action starts after cancellation.

Completion counts come directly from `ExecuteReport`. The completed plan and results remain read-only for inspection, with no automatic post-sync scan. Press `e` to toggle a virtualized per-action error list; severe restoration errors are highlighted. Use `c` for an explicit, confirmed fresh comparison.

### Comparison display

The main screen shows full relative paths in separate left and right panels, with the proposed action in the central column. Case-insensitive matches retain each side's actual path spelling. The sorted rows include files, symlinks, directories and issue-only entries such as unsupported special files. Rendering is virtualized: only visible rows are prepared for each frame.

The default view hides `Equal` rows unless they have an associated issue. Status totals come directly from the cached plan summary and include copies, replacements, deletions, byte counts, conflicts and skips. Filtering or hiding rows never removes work from the plan.

Row indicators are:

| Indicator | Meaning |
|---|---|
| `[F]`, `[D]`, `[S]` | File, directory or symlink |
| `[D+]` | Nonempty directory with a derived, read-only action |
| `[?]` | Entry known only through a scan issue |
| `!` | Warning or structural scan/hash issue |
| `!!` | Structural comparison conflict |
| `?` | Unsupported special file |
| `*` before an action | User override |
| Parentheses around an action | Derived directory action |

Non-UTF-8 paths are converted lossily only for terminal display and filtering. Their native core paths remain unchanged.

### Controls

| Key | Action |
|---|---|
| `Up`, `Down`, `j`, `k` | Move selection in the comparison or error list |
| `PageUp`, `PageDown` | Move by one viewport |
| `Home`, `End` | Move to the first or last row |
| `a` | Toggle non-equal and all-row views |
| `/` | Start or resume a case-insensitive display-only path filter |
| `Enter` while filtering | Finish editing and keep the filter |
| `Backspace` while filtering | Delete the last filter character |
| `h`, `l` | Copy to the left or right when legal |
| `d` | Select the legal orphan deletion action |
| `Space` | Skip the selected row |
| `r` | Restore the selected row's proposed action |
| `m` | Toggle update and mirror without rescanning |
| `s` | Open the synchronization risk summary |
| `e` | Toggle execution error review |
| `Esc` | Close a dialog, error view or help, or clear the display filter |
| `c` | Start a fresh comparison, confirming discarded work first |
| `?` | Show or close help |
| `q` | Quit, confirming active work or overrides and waiting for cleanup |
| `Ctrl-C` | Request controlled cancellation and exit with code `130` |

Printable characters entered while filtering become part of the query, including `q` and `c`. Press `Enter` to return to normal controls.

Comparison progress reports the current phase, relative path, scanned entry count and issue count. Repeated `c` presses queue only one replacement comparison. The previous worker must finish cancellation before the new one starts, and stale worker messages are ignored. Previous results remain visible and navigable while the replacement comparison runs, but plan edits are locked until it finishes. Structural scan or hash issues are displayed and prevent planning and synchronization for that comparison. Terminal state is restored on normal exit and application errors after any active execution worker has terminated.

### Interactive workflows

**Review.** Start the TUI, wait for the comparison, and move with `j`/`k` or the arrow keys. Press `a` to include equal rows and `/` to narrow the display. The status area shows the cached plan totals, which are unaffected by display filtering.

**Override.** Select a row and press `h` or `l` to force a copy direction, `d` to delete a one-sided entry, `Space` to skip, or `r` to restore the proposed action. Illegal keys leave the plan unchanged and explain why. Overridden actions are marked with `*`. Press `m` to switch between update and mirror; if overrides exist you must confirm that they are discarded.

**Confirm.** Press `s`. The dialog lists both roots, mode, compare options, persistent filter count, deletion policy, copy, replacement and deletion totals, conflicts, skips, overrides and versioning destinations. Nothing has been touched yet. Only `y` approves (after typing `DELETE` for permanent deletion); `n`, `Esc` and `Enter` cancel. Every destructive workflow therefore passes through this displayed plan and an explicit approval.

**Cancel.** During execution editing is locked. `q` (after confirmation) or `Ctrl-C` requests cooperative cancellation: the active action finishes or cleans up, no new action starts, and the process exits with code `4` (`q`) or `130` (`Ctrl-C`). After a run, press `e` to review per-action errors and `c` to start a confirmed fresh comparison.

### Display filter versus persistent filters

The `/` filter is a case-insensitive, display-only substring filter. It never changes the plan, totals or approved work, and it is cleared with `Esc`. Persistent filters (`--filter`, `--filter-file` or a profile's `filters`) are different: they are applied while scanning, so excluded entries are absent from the comparison and can never be copied or deleted. They are fixed for a TUI session; start a new session or save a profile to change them.

## Filters

Persistent filters use one ordered gitignore-style rule list:

```text
target/
*.tmp
!keep.tmp
```

- `pattern` excludes matching entries and `!pattern` re-includes them. The last matching rule wins; there is no separate whitelist precedence.
- A rule matches an entry when it matches the entry itself or any of its ancestor directories, so `target/` excludes everything beneath `target`. A later negated rule such as `!target/keep.txt` can re-include a descendant.
- Rules apply identically to both roots and are root-relative with `/` as the logical separator. A leading `/` anchors a pattern, a trailing `/` matches directories only, and `*`, `?`, `[...]` and `**` follow gitignore glob rules.
- Blank lines and lines starting with `#` are ignored. Invalid patterns fail before scanning.
- Excluded entries produce no copies or deletions, and excluded destination data is never touched.
- An excluded directory is not traversed when no later negated rule could re-include a descendant. Read errors inside such completely excluded subtrees do not block synchronization. If a later negation prevents pruning, an unreadable directory still blocks synchronization.
- Matching is case-sensitive unless the effective case policy is known to be case-insensitive (`--case insensitive`, or `auto` on a volume that reports it). No Unicode normalization is applied.
- `.gitignore`, global Git excludes and hidden-file rules are never read or applied implicitly.

The CLI supports repeated `--filter <PATTERN>` options and repeated `--filter-file <PATH>`. Rules from filter files come first (in the order given), followed by `--filter` rules. Supplying any CLI filter replaces the filters of a loaded profile.

Changing persistent filters requires a fresh scan. This is separate from the TUI `/` display filter.

## Profiles

Profiles live in `profiles.toml` inside the platform configuration directory (for example `~/.config/litefilesync` on Linux, `~/Library/Application Support/litefilesync` on macOS and `%APPDATA%\litefilesync\config` on Windows). Set `LITEFILESYNC_CONFIG_DIR` to use another directory. The schema is versioned:

```toml
schema_version = 1

[profiles.work]
left = "/absolute/path/left"
right = "/absolute/path/right"
mode = "update"
hash = false
mtime_tolerance_ms = 2000
case_sensitivity = "auto"
delete_policy = "versioning"
left_versioning_path = "/absolute/backups/left"
right_versioning_path = "/absolute/backups/right"
filters = [
  "target/",
  "*.tmp",
  "!keep.tmp",
]
```

Only `left` and `right` are required. Profile rules:

- Roots and configured versioning paths must be absolute, and backup paths must not overlap each other or either root.
- Profile paths must be UTF-8. Direct CLI paths still support non-UTF-8 values.
- Filters are stored inline, making profiles self-contained; `profile save --filter-file` copies the rules into the file.
- Unknown fields, unsupported schema versions, invalid policies and invalid filters are errors reported before scanning or synchronization.
- `delete_policy` is `versioning` or `trash`. Permanent deletion and `--yes` have no profile field and cannot be persisted.
- Non-root options use `CLI > profile > default` precedence. A CLI `--filter` or `--filter-file` replaces the profile's filter list, and `--no-hash` overrides `hash = true`.
- Positional roots cannot be combined with `--profile`.
- `profile save` stores roots as absolute paths, refuses to replace an existing profile unless `--force` is given, writes the file through a temporary file and a rename, and never executes synchronization.
- `sync` prints a `SETTINGS` line (profile name, hash, tolerance, case policy, filter count) with the plan, and the TUI header and confirmation dialog show the same effective values.

## Exit codes

| Code | Meaning |
|---|---|
| `0` | `compare`: no differences. `sync`: required actions completed without conflicts or errors. Dry run: no proposed changes or conflicts. TUI: quit without a failed or incomplete execution |
| `1` | `compare`: differences found. Dry run: proposed changes or conflicts |
| `2` | CLI usage error reported by `clap` |
| `3` | Scan, hash, comparison or validation failure before modifications, including TUI execution validation |
| `4` | Partial execution, failed action, changed file or unresolved conflict, including TUI cancellation through `q` |
| `5` | Confirmation declined or interactive confirmation unavailable |
| `130` | Interrupted with Ctrl-C |

Intentional update-mode skips do not cause exit code `4`. An unresolved conflict does.

## Recovery and limitations

- **Versioning layout and retention.** Replaced and deleted data is moved under `<target-root-name>.litefilesync-backup/<UTC-timestamp>-<pid>/<original-relative-path>` beside each root (or the configured path). To recover a file, copy it back from the newest run directory that contains it. Backups are never pruned; delete old run directories yourself.
- **Atomicity.** Copies become visible through a final rename. The backup-and-replace sequence is not one atomic transaction, and there is no global rollback.
- **Power loss.** Temporary file contents are flushed, but directory and metadata durability are best effort and platform dependent.
- **Concurrent writers.** Snapshot revalidation is best effort. Without `--hash`, a change that preserves size and mtime can go unnoticed.
- **Crash leftovers.** Temporary files left by a crash are never removed automatically. They appear as ordinary entries in the next scan and need reviewed approval to delete.
- **Filter case handling.** See [Filters](#filters): filters follow the effective case policy and apply no Unicode normalization.
- **Version 1 exclusions.** See [Non-goals](#non-goals-for-version-1): there is no stateful bidirectional synchronization, rename detection, remote storage or automatic conflict resolution. Manual opposite-direction copies are one-off row overrides, not a bidirectional algorithm.

## Performance and scale

Version 1 is designed around these constraints:

- Scan and comparison results are held in memory without a state database.
- The design target is 500,000 entries per side without blocking the UI.
- Rendering and hit-testing depend on viewport size, not total row count.
- Summaries are cached and updated incrementally after edits.
- File copying and hashing use fixed-buffer streaming.
- Scanning/comparison and execution use separate workers.
- Execution is sequential to preserve deterministic safety ordering.
- Progress messages are coalesced to approximately 10 to 20 updates per second.
- Large-tree virtualization tests use synthetic rows rather than fragile CI timing thresholds.

These are architectural guarantees, not hardware-independent throughput promises.

## Development

### Task workflow

The implementation plan is split into 40 individual task files:

- [`docs/tasks/README.md`](docs/tasks/README.md) contains the flat index and global invariants.
- [`LFS-001`](docs/tasks/LFS-001.md) initializes the workspace.
- Every other task declares its dependency and acceptance criteria in its own file.
- A task is marked complete only after its deliverable, tests and acceptance criteria are satisfied.

### Verification

After `LFS-001` creates the Cargo workspace, use:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

GitHub Actions runs the same checks on Linux, macOS and Windows with stable Rust.

Integration tests use temporary directory trees and cover:

- Mirror and update behavior.
- Dry runs and declined confirmation.
- Empty files, empty directories, Unicode and non-UTF-8 paths where supported.
- Symlinks and special files where supported.
- Permission errors under suitable test users.
- Case-sensitive and case-insensitive path policies.
- Source and destination changes during execution.
- Deterministic modification-during-copy hooks.
- Backup, replacement and restoration failures.
- Cancellation and independent per-file errors.
- Virtualization with at least 500,000 synthetic rows.

Tests that require privileges or desktop services are conditional. Destructive tests use versioning rather than requiring a real system trash.

### Contributing

Read [`AGENTS.md`](AGENTS.md) and the task files before changing behavior. Keep the one-way dependency `litefilesync` to `litefilesync-core`, write code, comments and documentation in English, keep the safety guarantees above intact, and run the three verification commands before submitting a change. This is a clean-room project: do not use or consult FreeFileSync source code.

## License

`litefilesync` is distributed under either of:

- MIT License
- Apache License, Version 2.0

at your option, expressed in Cargo metadata as `MIT OR Apache-2.0`.
