# DAM — Project Continuity Platform

**DAM** is a modern developer platform and command-line tool for tracking, snapshotting, and restoring the state of your projects over time. Created by **oneam**, DAM is written primarily in Rust.

> **Current release: DAM 0.7.1** — the project remains under active development.
>
> DAM is currently in active development. The architecture, command-line interface, and internal APIs continue to evolve. v0.6.0 represents a major step forward with enhanced project sharing, release management, and Git interoperability.

---

## 1. What is DAM?

DAM evolved from a standard Version Control System (VCS) into a comprehensive **Project Continuity Platform (PCP)**.

If you've ever wished you could:

* Save a checkpoint of your work
* Branch off to experiment safely
* Merge divergent work
* Restore a project to a known state
* Package an entire project for someone else
* Clone and import projects from network URLs just like Git
* Manage stable versions and releases independently

DAM is designed for exactly that.

Rather than focusing solely on tracking changes, DAM focuses on preserving the **continuity of a project**—its history, configuration, environment, files, and the context required to continue working on it.

---

## 2. The Problem DAM Solves

Traditional version control systems primarily ask:

> **"What changed?"**

DAM asks a broader question:

> **"How can this project be preserved, understood, recreated, and continued anywhere?"**

Maintaining project continuity often requires combining multiple disconnected tools for:

* Version history
* File collection rules
* Environment metadata
* Project setup
* Credential management
* Project packaging and distribution
* Release and version management
* Network-based project sharing

DAM brings these capabilities together into a single, cohesive platform, treating project continuity as critical infrastructure.

---

## 3. How DAM Differs

### Unique Architecture

DAM is not built on top of Git, nor is it intended to be a reskin of Git. It uses its own model for representing and preserving project state. However, it fully interoperates with Git repositories.

### First-Class Project Packaging

Beyond tracking files, DAM can export complete projects into `.dam` archives containing:

* Project metadata
* Environment setup commands
* Provider profiles
* Project state
* Pre-assigned releases and stable versions

### Strict Allowlisting

File collection is governed by `.purities` (allowlists) and `.impurities` (blocklists), with deterministic conflict resolution.

This replaces error-prone, exclusion-only approaches with explicit rules defining what is permitted to enter a collection.

### Integrated Secrets Management

DAM includes a built-in credential manager that can interface directly with:

* The operating system's Keychain
* A local AES-256-GCM encrypted vault

Sensitive credential values are managed by DAM rather than stored as plaintext configuration. Vault master passwords may be provided through a protected password-file path for server automation; avoid putting password values directly in environment variables.

### Release & Stable Version Management

DAM separates concerns into three distinct tracking systems:

* **Seals** — Immutable snapshots of work in progress (stream-local)
* **Releases** — Named, distributable versions for external consumption
* **Stable Versions** — Stream-specific long-lived markers for compatibility

### Git-Compatible Import & Clone

Import projects directly from Git repositories or download `.dam` archives over HTTP/HTTPS, with full support for branching and Git-to-DAM conversions. Remote downloads have bounded time and size, use private temporary files, and Git cloning cannot invoke terminal credential prompts. `.seal` and `.zip` imports reject unsafe paths, links, special files, and archives exceeding the entry or expanded-size limits.

---

## 4. Core Terminology

DAM uses terminology inspired by water control systems. These terms are primary concepts within DAM and should not be treated as direct equivalents of concepts from other version control systems.

| Term           | Definition                                                                                                                 |
| -------------- | -------------------------------------------------------------------------------------------------------------------------- |
| **Reservoir**  | The totality of a project's continuity, including history, configuration, and state. Contained in the `.dam` folder.       |
| **Collection** | A holding pool of files selected to be saved in the next snapshot, governed by purity rules.                               |
| **Seal**       | An immutable, preserved historical snapshot of everything currently in the collection.                                     |
| **Timeline**   | The complete chronological history of seals on the current stream.                                                         |
| **Stream**     | An independent, parallel flow of development that can be switched between.                                                 |
| **Flowinto**   | The act of shifting the active workspace into a different stream.                                                          |
| **Apply**      | Restoring workspace files to match a specific seal.                                                                        |
| **Sync**       | Pushing or pulling seal history and file objects between a local reservoir and a cloud platform, such as GitHub.           |
| **Drain**      | Clearing a section of the reservoir, such as emptying the collection area.                                                 |
| **Export**     | Packaging a seal or an entire project into a portable archive for sharing.                                                 |
| **Release**    | A named, tagged snapshot of the project suitable for distribution and version tracking.                                    |
| **Stable**     | A stream-scoped version marker used to denote long-lived or release-ready branches.                                        |
| **Provider**   | A project-type profile, such as Flutter or Custom, that defines environment checks and setup commands for project exports. |

---

## 5. Architecture & the `.dam` Reservoir

At a high level, DAM operates on an immutable snapshot architecture.

When you initialize a project with `dam source`, DAM creates a hidden **`.dam` directory**, known as the **Reservoir**.

The Reservoir is the brain of the project and stores components such as:

* **Object Blobs** — The actual compressed data of tracked files.
* **Indices & Timelines** — A Directed Acyclic Graph (DAG) representing snapshot history.
* **Stream Metadata** — Information about parallel flows, including descriptions, goals, notes, and owners.
* **Releases** — Named version snapshots with metadata for distribution.
* **Stable Versions** — Stream-specific version markers.
* **Vault** — A secure `vault.bin` file when using the local encrypted credential manager instead of the OS Keychain.
* **Config** — Reservoir-level configuration such as `config.toml` and credential-related metadata.

---

## 6. Installation & Setup

### From Source

> **Note:** DAM is written primarily in Rust. Building from source is the standard installation method.

Ensure that [Rust and Cargo](https://rustup.rs/) are installed on your system.

Clone the repository and build the CLI:

```bash
git clone <dam-repo-url>
cd dam
cargo install --path .
```

To build an isolated, optimized release binary that is available from any directory without
replacing an existing `dam` command, run:

```bash
bash scripts/dam-local
```

This installs `dam-local` under `~/.local/bin` and keeps its Cargo release artifacts under
`~/.local/share/dam/local-release`. Add `~/.local/bin` to your `PATH` if needed; the installer
prints a reminder when it is missing. You can run `dam-local` anywhere after installation. Override
the install directory, command name, or isolated build-data directory with `DAM_LOCAL_BIN_DIR`,
`DAM_LOCAL_BIN_NAME`, or `DAM_LOCAL_HOME` respectively.

You can verify the installation and check for available CLI updates with:

```bash
dam update
```

### Arch Linux (AUR)

DAM is available in the Arch User Repository:

```bash
yay -S dam
# or
paru -S dam
# or manually
git clone https://aur.archlinux.org/dam.git
cd dam
makepkg -si
```

---

## 7. Basic Usage

For a complete reference covering every top-level command, subcommand, option, default, and
safety behavior, see the [DAM Command Reference](COMMANDS.md). You can also run `dam --help` or
`dam <command> --help` for help from your installed version.

The following workflow demonstrates a standard DAM project lifecycle:

1. Initialize a reservoir
2. Define collection rules
3. Collect project state
4. Seal the collected state
5. View project history
6. Export and share

### 7.1 Initialize the Reservoir

Navigate to your project directory and run:

```bash
dam source
```

This launches an interactive setup wizard for configuring your project, including options such as:

* Project name
* Conflict resolution
* Provider profiles

Alternatively, initialize with a specific provider:

```bash
dam source --profile flutter
dam source -n "My App"
```

---

### 7.2 Define Purities

Create a `.purities` file to explicitly define which files may be collected.

DAM operates on strict allowlists by default.

Example:

```text
src/**
README.md
pubspec.yaml
```

Only files matching the configured purity rules are eligible for collection.

---

### 7.3 Collect State

Scan the current directory and stage matching files into the Collection:

```bash
dam collect .
```

Override rules on-the-fly:

```bash
dam collect . --rule-priority purities
dam collect . --override-impurities
```

---

### 7.4 Seal the State

Create an immutable snapshot of the currently collected environment:

```bash
dam seal "Established core project structure"
```

View recent seals:

```bash
dam seal --list 5
dam seal --list-global 10
```

`--list` is limited to the active stream; `--list-global` shows the newest seals across streams,
including each seal's stream name.

---

### 7.5 View History

View the project's historical timeline:

```bash
dam timeline --graph
```

The graph defaults to `main` and the active stream. Use modes and filters to keep it readable:

```bash
dam timeline --graph --mode lanes --limit 30
dam timeline --graph --mode compact --stream main --limit 20
dam timeline --graph --mode full --all --limit 50
dam timeline --limit 10 --since 2026-12-01
```

`lanes` gives one stream lane per line, `compact` gives a minimal newest-first table, and `full`
shows parent, merge, divergence, broken-parent, and cycle detail. Normal `dam timeline` output is
compact and limited to 20 seals by default.

Inspect the reservoir and workspace with richer detail:

```bash
dam inspect
dam inspect --full --limit 50
dam inspect --tracked
dam inspect --ignored
dam inspect --files
dam inspect --rules
dam inspect --archive ./PROJECT.dam --limit 50
dam inspect ./PROJECT.dam
```

`--full` combines the latest-seal file list, ignored files, workspace inventory, nested rule counts,
and regular staged/workspace file views. `--limit` controls how many detailed paths are printed.

---

## 8. Advanced Features

### 8.1 Streams and Safe Context Switching

DAM supports independent Streams for parallel development.

Create a new stream:

```bash
dam stream create feature-login
```

Switch the active workspace to that stream:

```bash
dam flowinto feature-login
```

If unsealed files are present when switching streams, DAM can prompt you to create a temporary **Continuity Snapshot** to help prevent accidental data loss.

Inspect a stream's metadata:

```bash
dam stream inspect feature-login
```

Manage stream continuity:

```bash
dam stream goal feature-login "Complete login UI"
dam stream notes feature-login "Using Firebase Auth"
dam stream description feature-login "Login feature branch"
```

---

### 8.2 Releases & Stable Versions

DAM separates **Releases** (distributable versions) from **Stable Versions** (stream-scoped markers).

#### Creating Releases

```bash
dam releases create v1.0.0
dam releases create v1.0.0 --latest
dam releases create v1.0.0 --tags stable,production --description "Production release"
```

List and inspect releases:

```bash
dam releases list
dam releases inspect v1.0.0
dam releases inspect --latest
```

#### Assigning Stable Versions

Stable versions mark long-lived or release-ready branches:

```bash
dam stable assign v1.0.0 --stream main --latest
dam stable assign v1.0.0-beta1 --stream development --description "Next release candidate"
```

List and inspect stable versions:

```bash
dam stable list
dam stable inspect --latest
dam stable remove v1.0.0
```

---

### 8.3 GitHub Synchronization

DAM can map local Streams directly to remote Git branches, such as:

```text
refs/heads/main
```

Authentication is handled through DAM's internal Credential Manager.

Push local stream history to the configured remote repository:

```bash
dam sync --action push
```

Pull remote changes:

```bash
dam sync --action pull
```

Preview file-level differences without changing local or remote state:

```bash
dam sync --diff
```

DAM refuses a push when the remote branch has commits missing locally. Review with `--diff`, pull
first, or explicitly replace remote history with `dam sync --action push --force`. A pull across
divergent histories downloads remote seals but keeps the local active seal by default; use
`dam sync --action pull --force` to select the remote history and force its workspace restore.
The short action form works too: `dam sync -a push --force` or `dam sync -a pull --force`.

DAM maintains a per-user reservoir list. Refresh and display it with `dam reservoirs`; this scans
the current directory through a maximum depth of two and removes stale entries. To sync across the
known list, use `dam sync-reservoirs`. It prompts for reservoir selection and syncs only `main` by
default (independent of `dam sync --all`, which refers to streams inside one reservoir). Failures
are logged while the batch continues. Use `--all` for noninteractive selection and
`--stop-on-error` to stop after the first failed sync:

```bash
dam reservoirs
dam sync-reservoirs
dam sync-reservoirs --all --action pull --stop-on-error
```

For unattended servers, enable safe per-reservoir automation mode:

```bash
dam settings server_mode true
```

Or set `DAM_SERVER_MODE=1` for one invocation. Server mode disables all prompts, uses conservative
refusals, emits structured JSON records for sync errors/conflicts, and exits nonzero when sync
fails or is blocked. It never implies `--force`; destructive/non-fast-forward operations still
require that explicit flag. Disable it with
`dam settings server_mode false`.

Timestamp metadata is always stored in UTC. Display it in your machine's local timezone (the
default) or explicitly in UTC per reservoir:

```bash
dam settings time_display local
dam settings time_display utc
```

This preference applies to seal lists and timelines, releases, stable versions, and archive
inspection; it does not rewrite stored timestamps. The interactive settings dashboard also
offers this option.

If a package-manager update fails, `dam update` offers a separate, explicit fallback to remove
the package-managed copy and install the checksum-verified binary under `~/.local/bin/dam`
(Linux/macOS) or `%LOCALAPPDATA%\\Programs\\DAM\\dam.exe` (Windows). DAM stages and verifies
the replacement before asking to uninstall, and leaves the package installation untouched if
download, verification, staging, or confirmation fails. Add the user-local binary directory to
your `PATH` if needed.

Sync releases intelligently:

```bash
dam sync --releases
```

---

### 8.4 Pull Request Workflows

DAM provides an interactive workflow for browsing open pull requests on a remote repository and checking them out into isolated local Streams.

For example:

```bash
dam pr checkout 19
```

This checks out Pull Request `#19` into a dedicated Stream named:

```text
pr-19
```

The active workspace is protected from unintended modification during the process.

List open pull requests:

```bash
dam pr list
```

---

### 8.5 Sealed File Integrity Protection

When pulling remote changes through operations such as `dam apply` or `dam pr checkout`, DAM verifies the hashes of files in the working directory against the latest Seal.

If unsealed modifications are detected, the operation stops or asks for explicit confirmation before writing. If confirmation is granted, DAM creates a private emergency backup before replacing existing files. The backup stores each original file as compressed, SHA-256-verified data under `.dam/emergency_backups/`. The same protection applies to merge application and project archive merges.

DAM retains at most 10 emergency backups by default. Change or disable the cap with:

```bash
dam settings emergency_backup_limit 10
dam settings emergency_backup_limit 0
```

List, preview, or restore an emergency backup:

```bash
dam recover --list
dam recover BACKUP_ID --preview
dam recover BACKUP_ID
```

Recovery validates every backup object and path before writing, asks for confirmation, and creates a second emergency backup of the current files before restoring. Recovery is cancelled if that second backup cannot be created.

---

### 8.6 Secure Credential Management

DAM includes a native Credential Manager for managing sensitive credentials such as:

* GitHub Fine-Grained Personal Access Tokens
* Classic Personal Access Tokens
* SSH keys
* Other provider credentials

Credentials can be stored using the operating system's Keychain or in a local AES-256-GCM encrypted vault.

Create a credential interactively:

```bash
dam creds create --alias github_token
dam creds create --vault  # Force local encrypted vault
```

In headless mode, DAM never prompts. Credential storage defaults to the encrypted vault and
requires explicit alias/type plus an owner-only secret file. On Unix, restrict both files to
`0600`. The vault password is supplied by a protected file path, not a command-line secret:

```bash
chmod 600 /run/secrets/dam-vault-password /run/secrets/github-token
DAM_VAULT_PASSWORD_FILE=/run/secrets/dam-vault-password \
    dam --no-input creds create --alias github-ci --type fine-grained \
    --secret-file /run/secrets/github-token
```

For encrypted project archives, use `DAM_PROJECT_PASSWORD_FILE` pointing to an owner-only file.
New encrypted payloads use a versioned stronger PBKDF2 setting; older archives remain readable.
Project exports now exclude common secret files (`.env*`, private keys, common cloud credential
files) regardless of the selected profile. A new archive is written to a private temporary file
and atomically replaces an existing export only after it is complete.

Global automation options:

* `--no-input` never waits for user input; confirmations default to safe refusal, and missing
    required values produce a message instead of an interactive prompt.
* `--yes` only approves confirmations explicitly designated safe by the command. It does not
    bypass exact-name destruction checks, overwrite prompts, or untrusted setup-command consent.

List and delete credentials:

```bash
dam creds list
dam creds delete github_token
```

---

### 8.7 Exporting and Importing Projects

DAM can package a specific historical Seal or an entire project setup into a portable archive, with support for selective inclusion of releases and stable versions.

#### Project Exports with dam.toml

Project exports are configured via **`dam.toml`**, which defines:

* Project metadata (name, provider, etc.)
* Setup commands (automatic or manual review)
* Export profiles (full, contributor, viewer access)
* Named branches (streams) to include
* Pre-assigned releases and stable versions

Example `dam.toml`:

```toml
[project]
name = "my-flutter-app"
provider = "flutter"
enforce_password_on_project_import = false
description = "A Flutter mobile app"

[setup]
commands = [
    "flutter pub get",
    "flutter clean"
]

[profiles.full]
description = "Full Admin Access"
include = [
    "**/*",
]
exclude = [
    ".git/",
    "build/",
    ".dart_tool/",
]

[profiles.contributor]
description = "Contributor Access"
include = [
    "**/*",
]
exclude = [
    ".git/",
    "build/",
    ".dart_tool/",
    "**/*.env",
]

streams = ["main", "develop"]
releases = ["v1.0.0", "v1.1.0"]
stable = ["v1.0.0-stable"]
```

#### Export a Seal

Export a single historical snapshot:

```bash
dam export seal seal_001 --zip
```

#### Export a Project

Export the current workspace as a DAM project:

```bash
dam export project my-app
dam export project my-app --profile contributor
```

This packages:
* All project files matching the profile
* `dam.toml` with setup and export configuration (always included, even if profile rules omit it)
* Selected stream metadata, profile-matching seals and their referenced objects, releases, stable versions, and the active stream pointer
* Portable `.dam/config.toml` settings, including reservoir name, GitHub repository target, encryption policy, and rule-conflict preferences
* Metadata and lossless Zstandard compression (versioned archive metadata allows older gzip archives to remain importable)

Machine-local or user-preference settings are not carried into project archives: credential aliases,
server mode, display timezone, overwrite-safety overrides, and nested-warning preferences are
omitted. Credentials themselves live in the user's global credential store and are never exported.
When imported into an existing reservoir, portable settings are merged while its local credentials,
active stream, staging area, and safety preferences are retained. Older archives without `dam.toml`
or portable reservoir settings receive a generated provider-based project config and a default
reservoir config on import.

Export writes a complete replacement archive beside the requested destination, then atomically
replaces an older `PROJECT.dam`. The existing archive is excluded from the new payload, so it is
never recursively zipped into itself.

#### Import a Project

Import a shared `.dam` archive:

```bash
dam import shared-app.dam
```

#### Clone & Import from Network

Clone a project directly from a Git repository:

```bash
dam import https://github.com/user/project.git
dam import git@github.com:user/project.git --branch develop
```

Import a `.dam` archive over HTTP/HTTPS:

```bash
dam import https://example.com/releases/my-app.dam
```

Merge cloned repository into current project:

```bash
dam import https://github.com/user/project.git --merge
```

---

### 8.8 Apply Shortcuts

Quickly apply seals without memorizing IDs:

```bash
dam apply --latest
dam apply --latest-global
dam apply seal_001 --preview
dam apply --release v1.0.0
dam apply --latest-release --preview
dam apply --stable v1.0.0 --stream main
dam apply --latest-stable --stream main
```

Release and stable selectors resolve to their recorded seal and use the same preview and
overwrite safeguards as applying a seal directly. Stable selectors default to the active stream.

---

### 8.9 Merging

> ⚠️ **Experimental**
>
> DAM's merge functionality is currently experimental and should not be considered ready for production workflows.

DAM merges the **current stream into the destination you name**. For example, `dam merge into release` means the active stream flows into `release`; DAM prints that direction before calculating the proposal. It does not change project files until approval. Review shows changed filenames first; select a file number to see its current-stream and final-proposal diffs. Filenames stay hidden while reviewing diffs until you enter `list` (or `l`) to show them again. Use `e <number>` to edit a proposal with `$VISUAL`/`$EDITOR`, `r <file-number> target|current` to resolve a conflict, `g` to open the review folder, `refresh` to import external proposal edits, `a` to approve, or `q` to leave the proposal pending. On approval, DAM updates and activates the destination stream while preserving pre-existing staged work. Add `--gui` to `dam merge into` or `dam merge review` to open the review workspace in the operating system's default folder app; DAM imports edits from `proposal/` when refreshed or approved. GUI opening is limited to interactive user terminals and never runs in server mode. DAM supports one pending proposal at a time: starting another merge, including `--diff`, is refused until the saved proposal is reviewed or explicitly discarded with the confirmed `dam drain merge_workspace` command, protecting the saved decisions and shared review artifacts from being overwritten.

Here, a **pending proposal** means a saved, not-yet-applied merge plan in `.dam/pending_merge.json`. It records the source and destination streams, the seal IDs used as inputs, the proposed files, the conflict policy, and conflicts that still need resolution. The proposal is saved so review can be paused with `q`, resumed with `dam merge review`, or left for a later interactive session. It does not update project files; `a` applies it only after approval. DAM checks that the recorded source/destination seal heads have not changed before applying.

The associated `.dam/merge_workspace/current/` directory holds generated review material: `manifest.json` describes each changed path, hashes, conflict state, and artifact paths; `files.txt` summarizes the changes; `diffs/` contains destination-to-current and destination-to-proposal text diffs; and `proposal/` contains editable copies of proposed file contents. These copies are not the live project files. Use `--gui` or `g` to open the folder in the OS's default folder app, edit files in `proposal/`, then enter `refresh` to import edits and rebuild the diffs (approval also imports the edits). Binary files may not have a readable text diff. `dam merge into release --diff` lists changed filenames without saving a pending proposal or altering project files, but it does generate/refresh this review workspace; it is refused while another proposal is pending because the artifact directory is shared. Choose a policy of `ask` (default), `keep-target` (destination wins), or `prefer-current` (current stream wins); `keep-current` and `prefer-incoming` remain aliases. Server mode refuses any conflicting merge.

Existing sparse seals do not encode file-deletion tombstones, so the merge engine cannot infer deletions from older history. Review deletions manually; this feature remains experimental.

If you want to discard saved review files without touching project files or seal history, run
`dam drain merge_workspace`. DAM asks for confirmation and refuses the destructive cleanup in
server/no-input mode.

Example:

```bash
dam merge into release --diff
dam merge into release --policy ask
dam merge into release --gui
dam merge review
```

---

## 9. Configuration & Rule Files

DAM has two related rule systems: `.purities`/`.impurities` control `dam collect`, while
`include`/`exclude` arrays in `dam.toml` control which files are packaged by project export.
Both accept Git-ignore-style patterns. Use forward slashes (`/`) in patterns on every platform.
Rule files are plain text with one pattern per line; TOML arrays are formatted one quoted pattern
per line for readability. Blank lines and comment lines beginning with `#` are ignored.

### `.purities`

`.purities` files define **allowlists**.

A file must match an applicable purity rule to be eligible for collection.

Example:

```text
src/
README.md
pubspec.yaml
analysis_options.yaml
!src/generated/
```

Positive patterns allow matching paths; a later `!` pattern cancels an earlier match within the
same rule file. Thus this example allows paths under `src/`, but removes `src/generated/` from that
allowlist. A file must finish with an allow match when any purity rules apply.

---

### `.impurities`

`.impurities` files define **blocklists**.

They can be used to explicitly exclude files or directories from collection.

Example:

```text
build/
.env
*.log
**/*.secret
!build/keep.txt
```

An impurity match blocks collection; a later `!` pattern cancels an earlier block in that same
file. Rules in a nested `.purities` or `.impurities` apply relative to the directory containing
that file and inherit into its descendants. A nested rule can override a matching parent rule of
the same type. Purities and impurities remain separate DAM rule sets: if a path matches both, DAM's
existing conflict policy still applies (default prompt and exclude, or the configured/CLI
`purities` or `impurities` priority). A negation in one file does not turn into a match in the
other file.

### Pattern format (Git-ignore compatible)

Patterns follow the familiar `.gitignore` syntax:

| Pattern | Meaning |
| --- | --- |
| `*.log` | Match this filename at any depth. |
| `build/` | Match a directory named `build` and everything beneath it. A trailing slash makes the pattern directory-only. |
| `/README.md` | Match only `README.md` at the rule file's directory root. |
| `docs/*.md` | Match Markdown files directly under `docs/`, not in deeper subdirectories. |
| `docs/**/*.md` | Match Markdown files at any depth under `docs/`. |
| `**/secrets/*.key` | Match `.key` files in any directory named `secrets`. |
| `file?.txt` | `?` matches one character; bracket expressions such as `[ab].txt` match a character set. |
| `\#literal` or `\!important` | Escape a leading `#` or `!` when it should be treated literally. |
| `!keep.txt` | Negate an earlier matching pattern in the same rule file or array. |

Without a slash, wildcard patterns such as `*.log` can match at any directory level. Literal
names containing no wildcard or slash, such as `src/` or `README.md`, are anchored to the directory
containing the rule file. Thus a root `.purities` with `src/` selects only the root `src/` directory,
while `**/src/**` explicitly selects `src` directories at any depth. A slash makes the remaining
pattern relative to the project root for `dam.toml` profile arrays or to the directory containing
the individual `.purities`/`.impurities` file. Leading `/` explicitly anchors it there. `**` spans
zero or more directory levels. These are Git-ignore-style globs, not regular expressions; shell
brace expansion and Git's repository-specific index/ignore behavior are not applied.

Negations are order-sensitive: put a negation after the rule it re-includes. For example, use
`build/` followed by `!build/keep.txt` to retain that file. DAM scans paths for collection and
export, so the re-included path can be selected even when its parent directory has an exclusion.

### `dam.toml` export profiles

Each profile's `include` array is an allowlist: a path must match at least one include rule. Its
`exclude` array is then applied as a blocklist; an exclude match removes the path unless a later
negation in that same array re-includes it. DAM's built-in sensitive-file exclusions (such as
`.env` files and private keys) remain in force even if a profile attempts to include those paths.

```toml
[profiles.contributor]
description = "Source and docs only"
include = [
    "src/",
    "docs/**/*.md",
    "README.md",
    "Cargo.toml",
    "Cargo.lock",
]
exclude = [
    "src/generated/",
    "**/*.secret",
    "!src/generated/checked-in-schema.rs",
]
```

Directory patterns such as `src/` include all files below that directory. A file pattern such as
`README.md` includes only the matching path, while `**/*.md` includes Markdown files at any depth.
Separate profiles can define different sets for full, contributor, or other export audiences.

Together, DAM's allowlists, blocklists, ordered negations, and unchanged conflict controls give
deterministic control over collected and exported project files.

---

## 10. Provider Profiles

DAM includes built-in provider profiles that define environment checks and default setup commands:

### Flutter Provider

The Flutter provider checks for a valid Flutter installation and provides sensible defaults:

```bash
dam source --profile flutter
```

### Custom Provider

For non-standard project types:

```bash
dam source --profile custom
```

Custom providers bypass environment checks and rely on explicit setup commands.

---

## 11. Contributing

Contributions from early adopters are welcome.

Because DAM's architecture and internal APIs are actively evolving, please coordinate with the maintainer, **oneam**, before beginning major refactors or architectural changes.

For detailed instructions on:

* Setting up the development environment
* Running tests
* Contributing code
* Submitting pull requests

See the repository's `CONTRIBUTING.md`.

---

## 12. License

Please refer to the repository's `LICENSE` file for information about usage and distribution terms.

---