# Repository guidance for coding agents

## Project overview

DAM is a Rust command-line Project Continuity Platform. It uses Rust edition 2024 and Cargo. Treat the checked-in code and command parser as the source of truth; this repository is under active development and some older prose/examples may not match current behavior.

## Repository map

- `src/main.rs` configures prompt/server behavior, locates the reservoir, and dispatches CLI commands.
- `src/cli.rs` defines the Clap command tree, argument names, aliases, defaults, and help text. Keep its definitions and `main.rs` dispatch in sync.
- `src/commands/base_commands/` contains command implementations. `src/commands/` re-exports those modules.
- `src/core/` contains shared project, credential, crypto, and reservoir logic.
- `src/providers/` contains provider detection/default project profiles; `src/platforms/` contains remote integrations such as GitHub.
- `tests/cli_workflows.rs` contains end-to-end CLI workflow coverage. Unit tests generally live alongside implementation modules.
- `README.md`, `COMMANDS.md`, and `CHANGELOG.md` are user-facing documentation. Keep command syntax/examples synchronized when CLI behavior changes.

## Implementation expectations

- Make focused changes that preserve established DAM behavior and on-disk compatibility. When changing serialized data, prefer serde defaults or explicit migrations where appropriate; retain documented legacy import compatibility.
- For CLI changes, update the Clap definition, command dispatch, relevant implementation, tests, and help/docs together. Keep examples syntactically consistent with actual positional arguments and flags.
- Prefer returning or reporting errors for filesystem, parsing, network, and archive failures rather than panicking. Do not use `unwrap()` on user-controlled input, untrusted archive data, or routine external I/O paths unless an invariant is clearly established.
- Treat imported archives and remote content as untrusted. Validate relative paths and entry types, reject traversal and unsafe links, and retain existing entry-count/expanded-size bounds. Do not weaken credential handling, overwrite checks, or destructive-command confirmations without an explicit requirement and tests.
- Never log credential values, vault passwords, private keys, or other secrets. Keep credentials in the credential manager rather than project archives or ordinary configuration.
- Preserve cross-platform behavior. Gate OS-specific APIs with `cfg` and avoid assuming Unix path/permission semantics on other platforms.
- Collection rules and project export profile rules use Git-ignore-compatible matching. Preserve the distinction between purity allowlists, impurity blocklists, profile include/exclude rules, nested rule scope, ordering/negation, and built-in sensitive-file protections.
- Avoid unrelated formatting churn. Do not edit generated or build output under `target/`.
- When adding a dependency, update `Cargo.toml` and `Cargo.lock` through Cargo and use the smallest suitable dependency/API surface.

## Validation

Run the most focused relevant test while iterating, then run the full required test suite before completing code changes:

```sh
cargo test --locked --all-targets
```

For the repository's complete local CI pipeline, run:

```sh
bash scripts/ci.sh
```

The CI script also builds documentation and reports formatting/Clippy checks. Those two checks are advisory on the current repository baseline; `DAM_STRICT_QUALITY=1 bash scripts/ci.sh` makes them required. Do not claim a quality check passed unless it was run successfully.

For documentation-only changes, verify links, command spellings, and examples against `src/cli.rs`, and run `cargo run -- --help` or the relevant `cargo run -- <command> --help` when CLI syntax is involved.
