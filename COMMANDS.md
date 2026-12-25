# DAM Command Reference

This is the detailed reference for DAM 0.7.0's top-level commands, nested commands, arguments, and options. For a short introduction and project workflow, see [README.md](README.md). `dam --help` and `dam <COMMAND> --help` show the options supported by the installed binary.

## Contents

- [Global behavior and options](#global-behavior-and-options)
- [Command overview](#command-overview)
- [Commands](#commands)
  - [`source`](#source)
  - [`inspect`](#inspect)
  - [`drain`](#drain)
  - [`destroy`](#destroy)
  - [`collect`](#collect)
  - [`seal`](#seal)
  - [`timeline`](#timeline)
  - [`stream`](#stream)
  - [`flowinto`](#flowinto)
  - [`apply`](#apply)
  - [`merge`](#merge)
  - [`export`](#export)
  - [`import`](#import)
  - [`settings`](#settings)
  - [`creds`](#creds)
  - [`sync`](#sync)
  - [`reservoirs`](#reservoirs)
  - [`sync-reservoirs`](#sync-reservoirs)
  - [`update`](#update)
  - [`pr`](#pr)
  - [`releases`](#releases)
  - [`stable`](#stable)
  - [`recover`](#recover)
  - [Settings keys](#settings-keys)
- [Common workflows](#common-workflows)

## Global behavior and options

DAM searches the current directory and its parents for the nearest `.dam` reservoir for most commands, then runs the command relative to that reservoir. `source` is the exception: it initializes or upgrades the reservoir in the current directory. `reservoirs` and `sync-reservoirs` refresh the global reservoir list by scanning the current directory, its immediate children, and grandchildren (maximum discovery depth: 2). They do not require the current directory itself to be a reservoir. Commands that do not find a reservoir may report that one is required. Starting a nested reservoir can trigger a warning/confirmation.

| Option | Meaning |
| --- | --- |
| `--no-input` | Never prompt. Required interactive values are not guessed; confirmations use conservative refusal behavior. Also enabled by `DAM_NO_INPUT=1` and DAM server mode. |
| `--yes` | Approve only confirmations explicitly classified as safe. It does not bypass destructive exact-name confirmations, overwrite checks, or every import/setup consent prompt. Also enabled by `DAM_ASSUME_YES=1`. |
| `-h`, `--help` | Print help for DAM or a command/subcommand. |
| `-V`, `--version` | Print the installed DAM version. |

`DAM_SERVER_MODE=1` enables noninteractive server behavior; `dam settings server_mode true` enables it for a reservoir. Server mode is conservative and never implies force. `DAM_ALLOW_PIPED_INPUT=1` enables supported piped interactive input. `DAM_DISABLE_PATH_CHECK=1` suppresses the startup warning when the running binary is not found on `PATH`.

## Command overview

| Command | Purpose |
| --- | --- |
| `source` | Create, configure, or upgrade a reservoir. |
| `inspect` | Inspect reservoir state or locate collection rule files. |
| `drain` | Clear the staging collection. |
| `destroy` | Remove or archive the local reservoir. |
| `collect` | Scan and stage files under collection rules. |
| `seal` | Save staged files as a snapshot or list seals. |
| `timeline` | Show the active stream's seal history, optionally graphically. |
| `stream` | Create, inspect, annotate, or delete development streams. |
| `flowinto` | Switch the active stream. |
| `apply` | Restore files from a seal, release, or stable version. |
| `merge` | Calculate or apply a merge from another stream. |
| `export` | Export a seal or a complete project archive. |
| `import` | Import a seal/project archive, directory, or Git repository. |
| `settings` | Read and update reservoir settings. |
| `creds` | Create, list, and delete credential aliases. |
| `sync` | Compare or transfer DAM history with a cloud provider. |
| `reservoirs` | Refresh and list known reservoirs, pruning paths that are no longer reservoirs. |
| `sync-reservoirs` | Select registered reservoirs and sync their `main` streams by default. |
| `update` | Check for and install a CLI update. |
| `pr` | List pull requests or check one out as a stream. |
| `releases` | Create and manage distributable release markers. |
| `stable` | Assign and manage stream-scoped stable versions. |
| `recover` | List, preview, and restore emergency backups made before overwrites. |

## Commands

### `source`

Initialize a reservoir in the current directory, create a provider project manifest, or upgrade an existing reservoir.

```text
dam source [--name <NAME>] [--profile <PROFILE>] [--upgrade]
```

| Option | Details |
| --- | --- |
| `--name <NAME>`, `-n <NAME>` | Supply the reservoir/project name to initialization. Without it, the setup wizard asks for a name. Supplying it does not necessarily skip other wizard questions. |
| `--profile <PROFILE>` | Generate a `dam.toml` using a provider template and exit. Recognized providers include `flutter`, `firebase`, `python`, `rust`, `js` (also `javascript`, `node`, `nodejs`); unrecognized values use the custom provider. This does not initialize `.dam`, and an existing `dam.toml` is not overwritten. |
| `--upgrade` | Upgrade the reservoir in the current directory to the current DAM structure/version. Errors if there is no current reservoir. Upgrade takes precedence over other source modes. |

Examples:

```sh
dam source
dam source --name "My Project"
dam source --profile rust
dam source --upgrade
```

### `inspect`

Show the active stream and staged collection, plus reservoir counts, workspace inventory, latest-seal files, ignored files, and rule structure.

```text
dam inspect [TARGET] [--rules] [--tracked] [--ignored] [--files] [--full] [--limit N] [--archive FILE]
```

- `TARGET`: optional archive path. Archive inspection is selected for targets ending in `.dam`; other target values do not change the normal reservoir dashboard.
- `--rules`: scan and display `.purities`/`.impurities` rule files and pattern counts.
- `--tracked`: show staging and files recorded in the active stream's latest seal, grouped by folder.
- `--ignored`: show workspace files matched by `.impurities` rules.
- `--files`: show the regular workspace file inventory, excluding `.dam` and `.git` internals.
- `--full`: enable rules, tracked, ignored, and file inventory output together.
- `--limit N`: maximum detailed file paths shown in each focused view (default 100).
- `--archive <FILE>`: explicitly inspect an exported `.dam` archive. This is equivalent to passing a `.dam` positional target and also works with clearer scriptable syntax. `--archive` conflicts with positional `TARGET`.

Archive inspection reports archive/version/compression/size, project name, exporter author, timestamp, provider/profile, setup commands, included streams, portable reservoir repository/configuration, payload entries, seals, streams, releases, stable versions, and packaged project files. Encrypted payload file contents require the configured project password and are not decoded for inspection.

```sh
dam inspect
dam inspect --full --limit 50
dam inspect --tracked
dam inspect --ignored
dam inspect --rules
dam inspect ./PROJECT.dam
dam inspect --archive ./PROJECT.dam --limit 50
```

### `drain`

Clear a reservoir section without deleting workspace files or past seals.

```text
dam drain <TARGET>
```

Targets are case-insensitive. `collection` empties `.dam/staging.json`. `merge_workspace` removes generated merge review diffs and `.dam/pending_merge.json` only after an interactive confirmation. Server and no-input modes refuse this destructive action; `--yes` does not bypass confirmation.

```sh
dam drain collection
dam drain merge_workspace
```

### `destroy`

Remove the reservoir or move it to a local archive directory. This affects `.dam` history and configuration, not tracked workspace files.

```text
dam destroy [--archive]
```

- `--archive`, `-a`: archive the reservoir as `.dam_archive` instead of deleting it outright. If a prior archive destination exists, DAM asks for additional confirmation before replacing it.
- Without `--archive`, DAM requires explicit confirmations (project name and `yes`, or `DESTROY` when no name is configured, followed by `yes`). `--yes` does not bypass these checks; `--no-input` therefore refuses rather than deleting.

```sh
dam destroy
dam destroy --archive
```

### `collect`

Scan a file or directory and add paths that pass the DAM rule engine to the staging collection. Nested `.purities` and `.impurities` apply to their directory and descendants. See [README rule documentation](README.md#9-configuration--rule-files) for pattern syntax and conflict semantics.

```text
dam collect <PATH> [--override-purities[=<FILE>]] [--override-impurities[=<FILE>]] [--rule-priority <PRIORITY>]
```

| Argument/option | Details |
| --- | --- |
| `<PATH>` | Required file or directory to scan. `.dam` internals are skipped. |
| `--override-purities[=<FILE>]` | With no value, ignore purity allowlists for this run. With a file path, use that file as the only purity rule source. Use `--override-purities=rules.txt` when supplying the optional path explicitly. |
| `--override-impurities[=<FILE>]` | With no value, ignore impurity blocklists. With a file path, use only that file for impurity rules. |
| `--rule-priority <PRIORITY>` | Resolve a path matching both types: `purities` includes it; `impurities` excludes it. Other values warn and fall back to the reservoir preference. |

Without overrides, rules are discovered dynamically while traversing. A purity rule set acts as an allowlist; impurity rules block. If a file matches both sets, the configured priority applies or DAM asks. Headless mode conservatively excludes unresolved conflicts. Explicitly targeted paths that fail a rule can also prompt for a one-off inclusion.

```sh
dam collect .
dam collect src/
dam collect . --override-purities
dam collect . --override-impurities=ci.impurities
dam collect . --rule-priority purities
```

### `seal`

Create a snapshot from staged files, or list recent seal history.

```text
dam seal [MESSAGE] [--list <N> | --list-global <N>]
```

| Argument/option | Details |
| --- | --- |
| `[MESSAGE]` | Seal description. Creates a seal from the staging collection; staging is cleared after successful creation. A message is required unless a listing option is used. |
| `--list <N>`, `-l <N>` | List up to `N` seals owned by the active stream, newest first along its first-parent history. Inherited seals owned by another stream are skipped. |
| `--list-global <N>` | List the `N` newest readable seal records across all streams, ordered by timestamp; each row includes its stream name. |

```sh
dam seal "Added authentication"
dam seal --list 5
dam seal --list-global 10
```

The two list options are mutually exclusive. A list limit of zero produces no entries. Seal IDs are generated by DAM; parent references form the history graph.

### `timeline`

Display seal history.

```text
dam timeline [--graph] [--mode lanes|compact|full] [--limit N] [--since TIME] [--stream STREAM] [--all]
```

- Normal timeline: compact active-stream history, newest parent-traversal order, with at most 20 entries by default. `--limit N` changes the count; `--since TIME` filters by RFC3339 timestamp or `YYYY-MM-DD`; `--stream` filters the output.
- `--graph`: display relationships. Default view is `lanes`, showing the `main` and active stream lanes, or only selected `--stream` lanes.
- `--mode lanes`: one line per stream lane with seal IDs and merge links. Best for broad but readable overview.
- `--mode compact`: newest-first table; minimal per-seal output.
- `--mode full`: detailed parent and broken-parent graph with merge/divergence context.
- `--all`: include every stream. Without `--all`, graph output defaults to `main` plus the active stream.

```sh
dam timeline
dam timeline --limit 10
dam timeline --since 2026-12-01
dam timeline --graph --mode lanes --limit 30
dam timeline --graph --mode compact --stream main --limit 20
dam timeline --graph --mode full --all --limit 50
```

### `stream`

Manage parallel development streams. With no subcommand, list available streams.

```text
dam stream [SUBCOMMAND]
```

#### `stream create`

```text
dam stream create <NAME> [--from <STREAM>] [--description <TEXT>] [--owner <TEXT>] [--priority <TEXT>] [--target <STREAM>]
```

Creates a stream but does not activate it. `--from` defaults to the currently active stream; the new stream starts from that stream's latest seal. If omitted, description, owner, priority, and target may be prompted. Defaults are `Standard workflow stream`, `$USER` (or `Unknown`), `High` for `main` / `Normal` otherwise, and the base stream respectively.

```sh
dam stream create feature-login
dam stream create experiment --from main --description "Try a new design" --owner "Dev Team" --priority Normal --target main
```

#### `stream inspect`

```text
dam stream inspect [NAME]
```

Inspect a named stream, or the active stream when `NAME` is omitted.

#### `stream delete`

```text
dam stream delete <NAME>
```

Delete a non-active stream. DAM asks before deleting the stream; if it owns seals, it asks separately whether to remove those seal files. These prompts are not bypassed by `--yes`.

#### Stream metadata commands

Each command takes a stream name and optional text. `--clear` clears the field and takes precedence over text if both are supplied.

```text
dam stream goal <NAME> [TEXT] [--clear]
dam stream notes <NAME> [TEXT] [--clear]
dam stream description <NAME> [TEXT] [--clear]
dam stream target <NAME> [TEXT] [--clear]
```

- `goal`: add goal text; multiple goals are supported. `--clear` removes all goals.
- `notes`: set stream notes; `--clear` removes them.
- `description`: set stream description; `--clear` removes it.
- `target`: set the stream's target branch; `--clear` removes it.

```sh
dam stream goal feature-login "Complete login UI"
dam stream notes feature-login "Use Firebase Auth"
dam stream description feature-login --clear
dam stream target feature-login main
```

### `flowinto`

Switch the active workspace stream.

```text
dam flowinto <NAME>
```

If the target stream has a seal, DAM attempts to restore its latest snapshot before changing the active stream pointer. Staged files may trigger an offer to create a safety seal. Existing local modifications can trigger overwrite checks; `--yes` does not bypass those checks. A stream without a seal can be selected without restoring files.

```sh
dam flowinto feature-login
```

### `apply`

Restore files from a seal, release, or stable version. Choose exactly one selector.

```text
dam apply [SEAL_ID] [SELECTOR] [--preview]
```

| Selector/option | Details |
| --- | --- |
| `[SEAL_ID]` | Apply a named seal. |
| `--latest` | Apply the latest seal on the active stream. |
| `--latest-global` | Apply the newest seal across streams. |
| `--release <NAME>` | Apply the seal referenced by a named release. |
| `--latest-release` | Apply the seal referenced by the latest-release pointer. |
| `--stable <VERSION>` | Apply a named stable assignment. |
| `--latest-stable` | Apply the latest stable assignment for the selected stream (default: active stream). |
| `--stream <STREAM>` | Select the stream used to resolve `--stable` or `--latest-stable`; invalid with other selectors. |
| `--preview`, `-p` | Show intended file changes without writing workspace files. |

Selector flags conflict at runtime. DAM validates paths, metadata, object hashes, and symlink boundaries before writing. Apply may offer to safety-seal staged work and checks for local overwrite risks; `--yes` does not bypass overwrite safeguards. Applying a seal restores its recorded files but does not delete unrelated files that are absent from that seal.

```sh
dam apply seal_001 --preview
dam apply --latest
dam apply --latest-global
dam apply --release v1.0.0
dam apply --latest-release --preview
dam apply --stable v1.0.0 --stream main
dam apply --latest-stable --stream main
```

### `merge`

Merge the **current stream into the selected destination stream**. DAM prints the direction before
calculating anything. Review starts with changed filenames only; enter a file number to open its
diff. No file diff is printed until selected. Approval changes the workspace to the merged result,
advances the destination stream with a two-parent seal, and leaves that destination active.

```text
dam merge into <DESTINATION> [--diff | --gui] [--policy ask|keep-target|prefer-current]
dam merge review [--gui]
```

- `<DESTINATION>`: stream to merge the current stream into.
- `--diff`: list changed files without creating a pending proposal or changing project files. DAM writes/refreshes the generated review artifacts under `.dam/merge_workspace/current/`. It is unavailable while a proposal is pending because the workspace is shared.
- `--gui`: open `.dam/merge_workspace/current` with the operating system's default folder app while the interactive review remains available in the terminal. Edit files under `proposal/`, then enter `refresh` (or approve directly) to import edits and refresh the diffs. The GUI is not launched for server, headless, or non-terminal sessions.
- `--policy ask`: leave divergent files marked as conflicts for explicit review (default).
- `--policy keep-target`: resolve conflicts in favor of the destination stream (`keep-current` is an alias).
- `--policy prefer-current`: resolve conflicts in favor of the current stream being merged (`prefer-incoming` is an alias).
- `dam merge review`: reopen a saved proposal.

Only one saved merge proposal is supported at a time. Starting another merge while
`.dam/pending_merge.json` exists is refused, so unresolved choices or external GUI edits cannot be
silently replaced or its shared review artifacts overwritten. Finish it with `dam merge review` or
explicitly discard it with the confirmed `dam drain merge_workspace` command first.

A **pending merge proposal** is DAM's saved plan for applying one merge; it is not an applied merge
and does not change project files. `.dam/pending_merge.json` records the source and destination
streams, the base/source/destination seal IDs used to calculate the merge, the proposed file
entries, the selected conflict policy, and conflict paths still needing resolution. Those seal IDs
let DAM reject approval if either stream has moved since the plan was made. DAM saves this file
before opening review, so `q`, EOF, or a headless run leaves the plan available for `dam merge review`.

The companion `.dam/merge_workspace/current/` directory is generated review material:

- `manifest.json` describes each changed path, its hashes, conflict state, and relative artifact paths.
- `files.txt` is a readable summary of the changed paths and their state.
- `diffs/` contains destination-to-current and destination-to-proposal text diffs when the files are UTF-8 text. Binary files may have no text diff.
- `proposal/` contains editable copies of the proposed file contents. These are review inputs, not the live project files.

Use the terminal commands to review/resolve, edit via `$VISUAL`/`$EDITOR`, or edit files in
`proposal/` with another app. `refresh` imports those edits into the saved proposal and regenerates
the manifest/diffs. Approval also imports them, then checks that conflicts are resolved and the
stream heads are unchanged, makes an emergency backup, applies the proposed files, and creates the
merge seal. Until that approval succeeds, the working project remains unchanged.

The review prompt lists only changed paths initially. Enter `g` to open the review folder at any time. Enter a file number to display the
current-stream and final-proposal diffs; the filenames stay hidden while reviewing diffs until you
enter `list` (or `l`) to show them again. Use `e <number>` to edit the proposed file with `$VISUAL`/`$EDITOR`,
`r <file-number> target|current` to choose the destination or current-stream version, `a` to
approve (followed by confirmation), or `q` to leave the proposal pending. Approval is blocked until
every conflict is resolved. DAM validates both stream heads, path safety and object hashes, creates
an emergency backup, then seals the result on the destination. Existing staged work is preserved.
`--yes` does not bypass approval.

Review artifacts live in `.dam/merge_workspace/current/`. `manifest.json` is versioned JSON with
stream/seal IDs, changed paths, hashes, conflict state, and relative paths to each per-file diff and
proposal file. `files.txt` is a simple filename list; `diffs/<path>.current.diff` and
`diffs/<path>.proposal.diff` are unified text diffs. Another app can read the manifest and these
artifacts without parsing terminal output.

Merge remains experimental. Existing sparse seals do not record file-deletion tombstones, so DAM cannot infer deleted paths from legacy history; review the proposal and handle deletions manually until deletion metadata is supported.

```sh
dam merge into release --diff
dam merge into release --policy ask
dam merge into release --policy prefer-current
dam merge into release --gui
dam merge review
dam merge review --gui
```

### `export`

Export a seal or project. A subcommand is required.

#### `export seal`

```text
dam export seal <SEAL_ID> [--zip]
```

- Default output: `<SEAL_ID>.seal`, a compressed DAM bundle containing seal metadata and needed object data.
- `--zip`: write `<SEAL_ID>.zip` with normal file contents and seal metadata for ordinary ZIP tools.

```sh
dam export seal seal_001
dam export seal seal_001 --zip
```

#### `export project`

```text
dam export project <PROJECT_NAME> [--profile <PROFILE>]
```

Requires a valid `dam.toml` profile. `--profile` defaults to `full`. Writes `<PROJECT_NAME>.dam` in the reservoir directory, replacing it only after a successful new archive has been written. The existing target is excluded from its own payload. Profile include/exclude rules and built-in sensitive-file protections control project files.

A project archive includes portable `dam.toml`/reservoir configuration and selected DAM workspace state (streams, seals and referenced objects, releases, and stable assignments), subject to the configured profile. Credential contents and local preferences are excluded. Payload compression is lossless Zstandard; older gzip archives remain importable. If project-import password enforcement is enabled, the required password can be supplied using `DAM_PROJECT_PASSWORD_FILE`.

```sh
dam export project my-app
dam export project my-app --profile contributor
```

### `import`

Import a directory, DAM project archive, seal bundle, ZIP, or supported Git repository source.

```text
dam import <SOURCE> [--merge] [--branch <BRANCH>]
```

| Option | Details |
| --- | --- |
| `<SOURCE>` | Local path or supported URL. Inputs include project directories, `.dam`, `.seal`, `.zip`, and Git repository URLs. |
| `--merge` | Merge a supported directory/Git import into the current reservoir rather than create a standalone imported workspace. Applicability depends on input type. |
| `--branch <BRANCH>` | Git branch/ref to check out when importing a Git repository. Ignored for non-Git inputs. |

```sh
dam import ./bundle.seal
dam import ./shared-project.dam
dam import https://example.org/project.dam
dam import https://github.com/user/project.git --branch develop
dam import https://github.com/user/project.git --merge
```

Network downloads and archive extraction are bounded and validate paths/types before writing. Git import converts checked-out repository content into DAM history; it creates a provider-default `dam.toml` when absent and preserves an existing one. Review any setup commands offered by a project archive before allowing them to run.

### `settings`

Display, read, or update reservoir settings.

```text
dam settings [KEY] [VALUE] [--interactive]
```

- No arguments: display current settings.
- `<KEY>` only: print that setting's value.
- `<KEY> <VALUE>`: update the setting.
- `--interactive`, `-i`: open the settings dashboard.

See [Settings keys](#settings-keys) for accepted names and aliases. Boolean values are lowercase `true` or `false`. `time_display` accepts `local` or `utc`. Setting one rule-conflict priority to `true` disables the other.

```sh
dam settings
dam settings github_repo
dam settings github_repo team/project
dam settings time_display utc
dam settings --interactive
```

### `creds`

Manage credential aliases. A nested subcommand is required.

#### `creds create`

```text
dam creds create [--alias <ALIAS>] [--vault] [--type <TYPE>] [--secret-file <FILE>]
```

- `--alias <ALIAS>`: non-empty name used to retrieve the credential.
- `--vault`: force encrypted local vault storage instead of the OS keychain.
- `--type <TYPE>`: credential kind: `fine-grained`, `classic`, `ssh-key`, or `generic` (accepted type synonyms may also be recognized).
- `--secret-file <FILE>`: read a secret from a protected file for headless use. The file must meet ownership/permission and regular-file checks. For SSH-key credentials, DAM records the protected file path rather than treating the path as key contents.

Interactive mode can prompt for omitted values. Headless mode requires explicit alias, type, and secret file and stores credentials in the encrypted vault. The vault password can be provided using `DAM_VAULT_PASSWORD_FILE`; password contents must not be supplied as CLI arguments.

```sh
dam creds create --alias github-main
dam creds create --vault --alias github-ci --type fine-grained --secret-file /run/secrets/github-token
```

#### `creds list`

```text
dam creds list [--vault]
```

List known credential aliases. `--vault` is accepted, but listing uses DAM's alias index and does not switch the listing source.

#### `creds delete`

```text
dam creds delete <ALIAS> [--vault]
```

Delete the named alias. `--vault` selects the encrypted vault backend. Backend selection can also depend on headless mode and how the credential was stored.

### `sync`

Compare or transfer stream history, seals, and file objects with a configured cloud platform.

```text
dam sync [STREAM] [--action <ACTION>] [--platform <PLATFORM>] [--force] [--diff] [--verbose] [--releases] [--clone <URL>]
```

| Argument/option | Details |
| --- | --- |
| `[STREAM]` | Stream to target; defaults to the active stream. |
| `--action <ACTION>`, `-a <ACTION>` | `push` or `pull`. Without it, DAM runs its default interactive/diff flow. |
| `--platform <PLATFORM>`, `-p <PLATFORM>` | Cloud provider; defaults to `github`. GitHub is the currently supported implementation. |
| `--force`, `-f` | Explicitly allow a non-fast-forward push, choose/apply remote history on pull, and bypass the main-stream warning. Does not mean “skip all safety checks.” |
| `--diff` | Show a read-only file-level local/remote comparison and return without syncing. |
| `--verbose` | Print detailed actions and diagnostics. |
| `--releases` | Run release synchronization instead of stream synchronization. The optional positional value is interpreted as a release name in this mode. |
| `--clone <URL>` | Clone/import a Git repository instead of normal sync. |

A push with no valid local seals exits before constructing a platform or making network requests. Non-fast-forward pushes are refused unless forced. A divergent pull preserves local history by default; force explicitly selects remote history and applies it. Headless/server mode never silently forces. Release mode is a separate flow and does not use every normal stream-sync option.

```sh
dam sync --diff
dam sync --action push
dam sync feature-login --action pull
dam sync --action push --force
dam sync --action pull --force
dam sync --releases
dam sync --clone https://github.com/user/project.git
```

### `reservoirs`

Refresh and print the persistent per-user reservoir list. The refresh scans only the current
directory through two levels below it, adds discovered reservoirs, and removes stale entries whose
paths no longer contain a `.dam` directory. Known reservoirs outside the scanned subtree remain in
the list as long as they still exist. The list is stored in `~/.dam-reservoirs.json` (or the
platform's user home directory equivalent).

```text
dam reservoirs
```

### `sync-reservoirs`

Refresh the registry from the current directory, then prompt to choose reservoirs from the global
list. Each selected reservoir runs the ordinary sync command for one stream (default: `main`). This
is separate from `dam sync --all`, which concerns streams within one reservoir. Sync results are
logged individually and summarized at the end; failures return a nonzero exit status. By default,
the batch continues after failures; `--stop-on-error` halts after the first failure. In headless
mode no selection is guessed; pass `--all` to select all registered reservoirs.

```sh
dam sync-reservoirs
dam sync-reservoirs --stream main --action pull
dam sync-reservoirs --all --action push --stop-on-error
dam sync-reservoirs --all --diff
```

Options include `--stream <STREAM>` (default `main`), `--action push|pull`, `--platform`,
`--force`, `--diff`, `--verbose`, `--all`, and `--stop-on-error`. `--force` has the same explicit
remote-history override behavior as `dam sync --force`.

### `update`

Check for a newer DAM release and follow the available update path.

```text
dam update [--notes]
```

This is the manual update command. `--notes` displays installed and available versions, the publisher's release summary and full-notes link, and what the update process will do for this installation; it never installs. Without `--notes`, DAM offers the appropriate update method. Package-manager installations are directed through their package manager where possible; binary replacement is staged and checksum-verified before installation. Package operations and replacement require explicit user consent. Other commands may perform an automatic update check in a terminal.

### `pr`

List open GitHub pull requests or check one out into a local stream. With no subcommand, list PRs and prompt for a selection.

#### `pr list`

```text
dam pr list
```

Lists open pull requests for the configured GitHub repository.

#### `pr checkout`

```text
dam pr checkout <NUMBER>
```

`NUMBER` is an unsigned PR number. DAM fetches the PR head into a dedicated `pr-<NUMBER>` stream and applies its snapshot, leaving other streams intact. Staged work may trigger a safety-seal prompt; workspace overwrite checks remain active.

```sh
dam pr
dam pr list
dam pr checkout 19
```

### `releases`

Manage project-wide named releases. With no subcommand, list releases.

#### `releases create`

```text
dam releases create <NAME> [--stream <STREAM>] [--description <TEXT>] [--tags <CSV>] [--latest]
```

Creates a release pointing to the latest seal of the selected stream (defaults to active stream). `--tags` accepts comma-separated tags. `--latest` updates the project-wide latest-release pointer. `latest` is reserved as a name. Duplicate names may prompt for replacement or use a generated timestamp suffix in headless mode.

```sh
dam releases create v1.0.0 --latest
dam releases create v1.1.0 --stream main --description "Production release" --tags stable,production
```

#### Other release commands

```text
dam releases list
dam releases inspect [NAME] [--latest]
dam releases delete <NAME>
```

- `list`: show releases, newest creation time first.
- `inspect`: show a named release; use `--latest` to resolve the latest pointer. When both are supplied, `--latest` takes precedence. If there is no valid latest pointer, DAM reports that rather than choosing an arbitrary release.
- `delete`: remove release metadata after confirmation. It does not delete the referenced seal; deleting a latest release does not necessarily clear the latest pointer.

### `stable`

Manage stable-version markers scoped to streams. With no subcommand, list assignments.

#### `stable assign`

```text
dam stable assign <VERSION> [--stream <STREAM>] [--description <TEXT>] [--latest]
```

Assign the current latest seal from the selected stream (defaults to active). `--latest` sets that stream's latest-stable pointer. `latest` is reserved as a version name. Duplicate assignments may prompt or receive a generated timestamp suffix when input is unavailable.

```sh
dam stable assign v1.0.0 --stream main --latest
dam stable assign v1.1.0-rc1 --description "Release candidate"
```

#### Other stable commands

```text
dam stable list
dam stable inspect [VERSION] [--latest]
dam stable remove <VERSION>
```

- `list`: show stable assignments.
- `inspect`: show a named version, or the current stream's latest assignment with `--latest`. This command can fall back to that stream's newest assignment if the pointer is missing; `apply --latest-stable` requires a resolvable latest pointer.
- `remove`: remove assignment metadata after confirmation; it does not delete the seal.

## Recovery

### `recover`

List and restore private emergency backups created before DAM overwrites existing workspace files during `apply`, `merge review`, and project archive merge operations. Backup blobs are compressed, and their uncompressed contents are SHA-256 verified during recovery.

```text
dam recover [BACKUP_ID] [--list] [--preview]
```

- `--list`, `-l`: list backups newest first, with creation time, reason, and file count.
- `[BACKUP_ID]`: restore that backup. DAM validates safe relative paths and every compressed object's hash before writing. It asks before replacing current workspace files.
- `--preview`, `-p`: show files that would be restored without writing them.

Before recovery writes files, DAM creates another emergency backup of current contents so the recovery can be undone. If that backup cannot be created, recovery is cancelled. Backups live under `.dam/emergency_backups/` and are removed if the reservoir is destroyed.

```sh
dam recover --list
dam recover BACKUP_ID --preview
dam recover BACKUP_ID
```

## Settings keys

Use `dam settings <KEY> [VALUE]`. The optional `reservoir.` prefix is accepted where applicable. Keys are normalized case-insensitively.

| Key | Accepted aliases | Meaning |
| --- | --- | --- |
| `name` | `reservoir.name` | Reservoir/project name. |
| `purities_overrides_impurities` | — | When `true`, purity allowlist matches win collection conflicts. |
| `impurities_overrides_purities` | — | When `true`, impurity blocklist matches win collection conflicts. |
| `suppress_nested_warning` | `suppress` | Suppress the nested-reservoir warning. |
| `enforce_password_on_project_import` | `enforce_password` | Require a password for protected project archive import/export policy. |
| `github_repo` | `repo` | GitHub repository target, normally `OWNER/REPOSITORY`. |
| `github_cred_alias` | `cred_alias` | Credential alias used for GitHub authentication. This stores an alias, not the secret. |
| `disable_overwrite_check` | — | Configure the overwrite-check setting. Use carefully; it weakens local-change protection. |
| `overwrite_check_exclude` | — | Comma-separated paths excluded from overwrite checking. |
| `emergency_backup_limit` | `backup_limit` | Maximum emergency backup snapshots retained; default 10. Use `0` to disable emergency backups. |
| `server_mode` | `server` | Enable or disable conservative, prompt-free server behavior. |
| `time_display` | `timezone`, `time_zone` | Display timestamps as `local` or `utc`; stored timestamps remain UTC. |

Boolean settings require lowercase `true` or `false`.

```sh
dam settings server_mode true
dam settings time_display utc
dam settings github_repo owner/project
```

## Common workflows

### Snapshot and inspect the current stream

```sh
dam collect .
dam seal "Describe this checkpoint"
dam seal --list 10
dam timeline
```

### Branch and switch streams

```sh
dam stream create feature --from main --description "Feature work"
dam flowinto feature
# make and collect changes, then seal
dam collect src/
dam seal "Implement feature"
dam flowinto main
```

### Preview and restore

```sh
dam apply --latest --preview
dam apply --latest
```

### Share or import a project

```sh
dam export project my-project --profile full
dam import ./my-project.dam
```

Review project setup instructions and archive contents before accepting any command that executes imported setup steps.
