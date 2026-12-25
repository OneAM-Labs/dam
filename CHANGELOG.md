# Changelog

Release notes for DAM 0.7.2 and earlier 0.7.x releases.

## DAM 0.7.2 — 2026-12-25

### Merge review and GUI folder workflow

- Added `--gui` to `dam merge into` and `dam merge review`; it opens the generated merge review workspace in the operating system's default folder app. The terminal review remains authoritative, and GUI opening is restricted to interactive user terminals (never server/headless sessions).
- Added the `g` open-folder and `refresh` review commands. Users can edit proposed copies under `.dam/merge_workspace/current/proposal/` in an external editor, import those edits into the pending merge, and regenerate the review diffs before approval.
- Documented the distinction between the pending plan (`.dam/pending_merge.json`), generated review artifacts (`.dam/merge_workspace/current/`), editable proposal copies, and live project files. External proposal edits do not touch the live workspace until approval.
- DAM now refuses to start another merge while one proposal is pending. This includes `--diff`, protecting both saved decisions and the shared review artifacts from being overwritten. Review the existing plan or explicitly discard it with the confirmed `dam drain merge_workspace` command.
- Expanded merge workflow tests for GUI flags, noninteractive/server restrictions, external proposal edits, and pending-proposal overwrite protection.

## DAM 0.7.1 — 2026-12-25

### DAM rules and export profiles

- Reformatted `dam.toml` and generated provider profile `include`/`exclude` values as multiline TOML arrays, one quoted pattern per line. Directory exclusions now use Git-ignore-style trailing-slash forms such as `.git/`, `build/`, and `target/`.
- `dam.toml` profile arrays and `.purities`/`.impurities` rule files now use Git-ignore-compatible glob syntax: `*`, `?`, bracket character classes, `/` anchoring, `**` recursive matching, directory-only trailing `/`, `#` comments, escaped leading `#`/`!`, and ordered `!` negation. These patterns are not regular expressions and do not use shell brace expansion or Git's index/status behavior.
- Profile paths are relative to the project root; `.purities` and `.impurities` paths are relative to the directory containing each rule file. Nested collection rules inherit downward, and later rules in a file can negate earlier ones. Purities remain the allowlist, impurities remain the blocklist, and DAM's existing conflict resolution (including `--rule-priority`) is unchanged. Built-in sensitive-file export exclusions still cannot be overridden by profile patterns.
- For profile logic, at least one `include` pattern must match. Exclude patterns then block matching paths unless a later negation in the same profile list re-includes the path. For collection, positive purity rules determine eligibility and impurity matches block; if both rules match, DAM's existing conflict policy applies.
- Pattern quick reference: `*.log` matches that filename at any depth; `build/` excludes the directory and descendants; `/README.md` anchors at that rules file's root; `docs/*.md` matches one level; `docs/**/*.md` matches recursively; `file?.txt` and `[ab].txt` use single-character and character-class matching; `\#literal` and `\!important` escape leading comment/negation characters. A leading `!` negates an earlier pattern, so order matters.
- Collection example (`.impurities`):

	```text
	# Ignore generated build outputs, but keep this checked-in fixture
	build/
	!build/fixtures/keep.txt
	*.secret
	```

- Export example (`dam.toml`):

	```toml
	[profiles.contributor]
	description = "Source and docs"
	include = [
			"src/",
			"docs/**/*.md",
			"README.md",
	]
	exclude = [
			"src/generated/",
			"**/*.secret",
			"!src/generated/checked-in-schema.rs",
	]
	```

- Wildcard-only patterns without an explicit slash, such as `*.log`, match at any depth. Literal names and slash-containing directory patterns are anchored to the directory containing the `.purities` or `.impurities` rule file; use `**/src/**` explicitly to select `src` directories at any depth. For `dam.toml` profile arrays, slash-containing patterns are relative to the project root. A trailing `/` makes a directory rule. Negations can re-include a descendant because DAM evaluates candidate paths rather than relying on Git's index; Git repository status and brace expansion are not part of this syntax. Built-in sensitive-file protections and DAM collection conflict controls remain in force.
- Fixed collection so plain names such as `src/`, `build/`, or `foldername/**` cannot accidentally match the same named directory elsewhere below the workspace; recursive matching requires an explicit `**/` pattern.
- See README section 9, “Configuration & Rule Files,” for the complete syntax reference and working examples.

### Project archive portability

- Project archives now always carry `dam.toml`, a sanitized portable reservoir config, the active stream pointer, selected stream metadata, profile-filtered seals and their referenced object blobs, releases, and stable-version records. Machine-local credential aliases, server/display preferences, and overwrite-safety overrides are not imported.
- Import restores a DAM reservoir around archived metadata, regenerates provider-default `dam.toml` and reservoir config for older archives that lack them, and merges portable settings without replacing an existing workspace's credentials, active stream, staging, or local safety preferences.
- Git repository imports now infer the provider and generate a default `dam.toml` when the repository has no project manifest; an existing manifest is left untouched.
- Project payloads now use lossless Zstandard compression at level 19; versioned metadata preserves import support for existing gzip archives. Exports are staged beside the destination and atomically replace an existing `PROJECT.dam`, which is skipped from the payload to prevent self-inclusion. Import validates paths, links, and bounded expanded size before merging the payload.

### Sync safety and automation

- Added `dam reservoirs` and `dam sync-reservoirs`: maintain and refresh a global per-user reservoir list with bounded depth-2 discovery and stale-entry pruning, then select reservoirs for batch sync (default stream: `main`) with per-reservoir logs, a final report, and optional `--stop-on-error`.
- Added `dam sync --diff` to show a read-only file-level local/remote comparison (`+` local-only, `-` remote-only, `~` changed or not present in the local blob cache).
- Explicit pushes now check the local seal chain before constructing a platform or making network requests; when there are no valid local seals, the command exits immediately with a clear message.
- Non-fast-forward pushes are refused by default. Review the difference, pull first, or explicitly force the remote ref with `dam sync --action push --force` (`dam sync -a push --force`).
- Pulls that detect divergent histories download remote seal data but preserve the local active seal by default. `dam sync --action pull --force` selects the remote history and applies it to the active workspace, explicitly bypassing local overwrite checks.
- Interactive pulls across divergent histories now let the user choose Remote Latest or Local Latest after downloading remote history. Headless/server pulls remain conservative and keep the local timeline unless `--force` is passed.
- Added `server_mode` reservoir setting (`dam settings server_mode true|false`) and `DAM_SERVER_MODE=1`. Server mode disables prompts, uses conservative decisions, emits JSON sync error/conflict records, and exits nonzero on sync failures. It never implicitly enables force.
- Corrected sync history accounting: missing or invalid local seal pointers are not counted as local commits, and DAM's `Initialize DAM Reservoir` / `.dam_keep` bootstrap commit is excluded from seal counts and pulled seal history.
- Added file-level GitHub tree comparison and tests for empty local histories and bootstrap commits.
- Improved GitHub error diagnostics using response status, accepted permissions, OAuth scopes, SSO and rate-limit headers when available.
- GitHub tree creation uses chunked requests and shrinks chunks on oversized requests. Workflow-file 404s report the likely required workflow permission; permanent 404s are not retried as if transient.
- Preserved `.dam_keep` and `.dam/` internals during remote deletion generation.
- GitHub blob uploads remain concurrent and resume from the repository-scoped blob cache; invalid cached mappings are cleared on applicable validation failures.

### CLI and local release installation

- Update availability is cached for 24 hours in a persistent per-user cache under the platform cache directory instead of a temporary-directory cache, avoiding repeated startup/network delays. Successful direct, package-manager, or standalone updates replenish the cache with the installed release manifest.
- Added global `--no-input` and `--yes` automation options. `--yes` only approves commands explicitly marked safe; destructive and exact-name confirmations remain protected.
- Added an isolated release installer: `bash scripts/dam-local` builds with Cargo's `--release` profile and installs `dam-local` under `~/.local/bin`, with build artifacts isolated under `$XDG_DATA_HOME/dam/local-release` (or `~/.local/share/dam/local-release`). Optional overrides: `DAM_LOCAL_HOME`, `DAM_LOCAL_BIN_DIR`, and `DAM_LOCAL_BIN_NAME`.
- The isolated installer does not replace the normal `dam` executable or use the repository's Cargo target directory.

### Credentials, vault and cryptography

- Headless credential creation requires an explicit alias, credential type, and protected secret file; vault storage is the default in headless mode.
- Credential aliases containing only whitespace (or no characters) are rejected by both the CLI and credential storage API. Blank master passwords are rejected across supported input paths; existing validation was confirmed and retained.
- Added `dam creds create --type ... --secret-file ...` for noninteractive provisioning.
- Added protected password-file inputs for the credential vault and encrypted project archives. Secret files are checked for symlinks, ownership, permissions, regular-file type, size and empty contents.
- Vault/index files use private permissions and safer writes; insecure vault files and unsafe credential directories are rejected. Credential debug output no longer exposes stored secrets.
- New encrypted payloads use versioned PBKDF2-HMAC-SHA256 with 600,000 iterations; legacy encrypted payloads remain readable.
- GitHub authentication no longer tries to create empty credentials in headless mode and avoids panics for common missing-auth/configuration cases.

### Import, export and restore security

- Remote imports use bounded connection/total timeouts, a 256 MiB download cap, random unique owner-only temporary files, and noninteractive Git credential behavior with clone timeouts.
- Before `apply`, `merge review`, and project archive merges overwrite existing workspace files, DAM now writes a private emergency backup containing SHA-256-verified file contents compressed with zlib.
- Emergency backups are capped at 10 retained snapshots by default. Set `dam settings emergency_backup_limit N` (alias `backup_limit`) to change the cap; `0` disables emergency backup creation.
- Hardened Git repository import conversion against filesystem and metadata failures: unsafe names and symlinks are rejected, files are processed without buffering entire large files, and branches that cannot be checked out are skipped with diagnostics rather than silently producing invalid conversion state.
- `.seal`/`.zip` imports stage in private temporary directories and reject traversal paths, links, special files, excessive entry counts and expanded archives over 1 GiB.
- Project exports exclude common secret paths regardless of profile and use private temporary archive files followed by atomic replacement of the destination only after a successful write.
- Seal application validates paths, metadata, object hashes and symlink boundaries before writing; corrupt, unsafe or incomplete snapshots are rejected before workspace changes.
- Declining a stream restore no longer changes the active stream pointer.

### Commands and options added or expanded

- Reworked merge as `dam merge into <destination>`: the current stream is merged into the named destination, which becomes active on approval. Review lists changed filenames first and shows per-file diffs only on selection. A versioned `.dam/merge_workspace/current/manifest.json`, file list, separate diff artifacts, and editable proposal files support external review tools. Server mode refuses conflicts; merge validates both heads, paths, and objects while preserving existing staging.
- Added project and issue-report URLs to top-level CLI help so crash and bug reports point to `https://github.com/OneAM-Labs/dam/issues`.
- Added `dam drain merge_workspace` to remove generated merge review files and the saved pending proposal only after interactive confirmation; server and no-input modes refuse this destructive cleanup.
- Added `dam update --notes` to show the installed/available versions, publisher-provided release summary, full notes link, and the planned update method without installing anything.
- `dam timeline --graph` now renders a useful stream-lane graph from parent relationships rather than timestamp-only columns. It identifies merge seals, divergence points, active/non-active stream heads, broken parents, roots, and cycles.
- `dam inspect --full` now includes the reservoir and workspace summary, staging and latest-seal tracked files, ignored workspace files, and workspace file inventory. `--tracked`, `--ignored`, `--files`, `--rules`, and `--limit N` provide focused views.
- `dam inspect --archive FILE` (and positional `.dam` targets) now reports archive size/version/compression, exporter, project/provider/profile, setup commands, portable repository and config metadata, streams, seals, releases, stable versions, payload entries, and packaged project files. Encrypted payload contents remain protected and are identified without decoding.
- `dam seal --list N` now lists only seals owned by the active stream while traversing its first-parent history; inherited seals from the source stream are not shown as entries.
- Added `dam seal --list-global N` to list the N newest seals across streams, ordered by parsed timestamp and labeled with each seal's stream.
- Added `dam recover --list` and `dam recover <BACKUP_ID> [--preview]` to inspect and restore emergency backups created before an `apply` overwrite.
- `dam apply --release NAME` and `dam apply --latest-release` apply release snapshots.
- `dam apply --stable VERSION --stream STREAM` and `dam apply --latest-stable --stream STREAM` apply stable snapshots.
- `dam sync --diff` previews file differences; `dam sync --force` (or `-f`) explicitly opts into force behavior for push/pull.
- `dam settings server_mode true|false` selects persistent per-reservoir headless server behavior.
- `dam creds create --type TYPE --secret-file PATH` provisions credentials from a protected file.
- `dam-local` installs and runs an isolated optimized release build.

## DAM 0.7.0 — Earlier 0.7.x changes

The earlier 0.7.0 development-cycle notes did not record a release date; the following changes are
preserved from the previous changelog rather than assigned invented dates.

- Added a local CI script, GitHub Actions test coverage, CLI workflow integration tests, and contributor instructions; formatting and Clippy remain advisory where existing repository issues prevent clean runs.
- Added safe package-manager-aware updating, an explicit direct updater option, and deferral when a package manager owns the binary.
- Corrected package-managed update guidance: package-manager installs are offered their package manager update, while non-interactive mode prints the exact command rather than attempting privileged updates or recommending `sudo dam update`.
- If a package-manager update fails, interactive users can explicitly choose to uninstall the managed package and install the checksum-verified standalone binary in their user-local bin directory; the default remains to keep the package installed.
- Added per-reservoir `time_display = "local"|"utc"` (default `local`) for displaying timestamps while retaining UTC as the stored canonical format.
- Updated stream switching so declining a target restore preserves the prior active stream.
- Added local isolated binary builds and release/stable snapshot application routes.
- Routed CLI line prompts through shared TTY-aware prompt handling so headless invocations do not block or treat EOF as approval.
