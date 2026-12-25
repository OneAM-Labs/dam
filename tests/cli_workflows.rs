use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use sha2::Digest;
use flate2::write::ZlibEncoder;
use flate2::Compression;

static NEXT_WORKSPACE_ID: AtomicU64 = AtomicU64::new(0);

struct TestWorkspace {
    path: PathBuf,
}

impl TestWorkspace {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after UNIX epoch")
            .as_nanos();
        let id = NEXT_WORKSPACE_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "dam-cli-test-{}-{nonce}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("test workspace should be created");
        Self { path }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_dam"));
        command
            .args(args)
            .current_dir(&self.path)
            .env("DAM_DISABLE_PATH_CHECK", "1")
            .env("HOME", &self.path)
            .env("USERPROFILE", &self.path);
        command
    }

    fn run(&self, args: &[&str], stdin: Option<&[u8]>) -> Output {
        self.run_with_env(args, stdin, &[])
    }

    fn run_with_env(&self, args: &[&str], stdin: Option<&[u8]>, envs: &[(&str, &str)]) -> Output {
        let mut command = self.command(args);
        command.envs(envs.iter().copied());
        if stdin.is_some() {
            command.stdin(Stdio::piped());
            command.env("DAM_ALLOW_PIPED_INPUT", "1");
        }
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("DAM process should start");

        if let Some(input) = stdin {
            child
                .stdin
                .take()
                .expect("stdin was configured as piped")
                .write_all(input)
                .expect("test input should be written");
        }

        child.wait_with_output().expect("DAM process should finish")
    }
}

impl Drop for TestWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn cli_help_and_version_are_available() {
    let workspace = TestWorkspace::new();

    let help = workspace.run(&["--help"], None);
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("DAM - Project Continuity Platform"));
    assert!(help_text.contains("source"));
    assert!(help_text.contains("collect"));
    assert!(help_text.contains("seal"));
    assert!(help_text.contains("https://github.com/OneAM-Labs/dam"));
    assert!(help_text.contains("https://github.com/OneAM-Labs/dam/issues"));

    let merge_help = workspace.run(&["merge", "--help"], None);
    assert!(merge_help.status.success());
    let merge_help_text = String::from_utf8_lossy(&merge_help.stdout);
    assert!(merge_help_text.contains("into"));
    assert!(merge_help_text.contains("review"));

    let merge_into_help = workspace.run(&["merge", "into", "--help"], None);
    assert!(merge_into_help.status.success());
    let merge_into_help_text = String::from_utf8_lossy(&merge_into_help.stdout);
    assert!(merge_into_help_text.contains("DESTINATION") || merge_into_help_text.contains("<DESTINATION>"));
    assert!(merge_into_help_text.contains("--diff"));
    assert!(merge_into_help_text.contains("--gui"));
    assert!(merge_into_help_text.contains("--policy"));
    assert!(merge_into_help_text.contains("prefer-current"));

    let merge_review_help = workspace.run(&["merge", "review", "--help"], None);
    assert!(merge_review_help.status.success());
    assert!(String::from_utf8_lossy(&merge_review_help.stdout).contains("--gui"));

    let update_help = workspace.run(&["update", "--help"], None);
    assert!(update_help.status.success());
    assert!(String::from_utf8_lossy(&update_help.stdout).contains("--notes"));

    let version = workspace.run(&["--version"], None);
    assert!(version.status.success());
    assert!(String::from_utf8_lossy(&version.stdout).contains(env!("CARGO_PKG_VERSION")));
}

#[test]
fn sync_diff_force_and_server_mode_settings_are_available() {
    let workspace = TestWorkspace::new();
    let help = workspace.run(&["sync", "--help"], None);
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("--diff"));
    assert!(help_text.contains("--force"));

    fs::create_dir_all(workspace.path.join(".dam")).unwrap();
    fs::write(
        workspace.path.join(".dam/config.toml"),
        "[reservoir]\nversion = \"0.7.0\"\nserver_mode = false\n",
    )
    .unwrap();
    let set = workspace.run(&["settings", "server_mode", "true"], None);
    assert!(set.status.success());
    assert!(fs::read_to_string(workspace.path.join(".dam/config.toml"))
        .unwrap()
        .contains("server_mode = true"));
    let read = workspace.run(&["settings", "server_mode"], None);
    assert!(read.status.success());
    assert!(String::from_utf8_lossy(&read.stdout).contains("true"));

    let set_timezone = workspace.run(&["settings", "time_display", "utc"], None);
    assert!(set_timezone.status.success());
    assert!(fs::read_to_string(workspace.path.join(".dam/config.toml"))
        .unwrap()
        .contains("time_display = \"utc\""));
    let read_timezone = workspace.run(&["settings", "time_display"], None);
    assert!(read_timezone.status.success());
    assert!(String::from_utf8_lossy(&read_timezone.stdout).contains("UTC") || String::from_utf8_lossy(&read_timezone.stdout).contains("utc") || String::from_utf8_lossy(&read_timezone.stdout).contains("local"));
    let set_backup_limit = workspace.run(&["settings", "emergency_backup_limit", "3"], None);
    assert!(set_backup_limit.status.success());
    assert!(fs::read_to_string(workspace.path.join(".dam/config.toml"))
        .unwrap()
        .contains("emergency_backup_limit = 3"));
    let read_backup_limit = workspace.run(&["settings", "emergency_backup_limit"], None);
    assert!(read_backup_limit.status.success());
    assert!(String::from_utf8_lossy(&read_backup_limit.stdout).contains("3"));
}

#[test]
fn sync_reservoirs_lists_known_reservoirs_and_requires_explicit_headless_selection() {
    let workspace = TestWorkspace::new();
    fs::create_dir_all(workspace.path.join("services/api/.dam")).unwrap();
    fs::create_dir_all(workspace.path.join("tools/worker/.dam")).unwrap();
    fs::create_dir_all(workspace.path.join(".dam")).unwrap();

    let help = workspace.run(&["sync-reservoirs", "--help"], None);
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("--all"));
    assert!(help_text.contains("--stop-on-error"));
    assert!(help_text.contains("--stream <STREAM>"));
    assert!(help_text.contains("[default: main]"));

    let result = workspace.run(&["--no-input", "sync-reservoirs"], None);
    assert!(!result.status.success());
    let output = String::from_utf8_lossy(&result.stdout);
    assert!(output.contains("services/api"));
    assert!(output.contains("tools/worker"));
    assert!(output.contains("Re-run with --all"));
    assert!(!output.contains(".dam/nested"));

    let list = workspace.run(&["reservoirs"], None);
    assert!(list.status.success());
    let list_output = String::from_utf8_lossy(&list.stdout);
    assert!(list_output.contains("Known reservoirs"));
    assert!(list_output.contains("services/api"));
    assert!(list_output.contains("tools/worker"));

    fs::remove_dir_all(workspace.path.join("services/api/.dam")).unwrap();
    let refreshed = workspace.run(&["reservoirs"], None);
    assert!(refreshed.status.success());
    let refreshed_output = String::from_utf8_lossy(&refreshed.stdout);
    assert!(!refreshed_output.contains("services/api"));
    assert!(refreshed_output.contains("tools/worker"));
}

#[test]
fn sync_reservoirs_reports_failures_and_stops_when_requested() {
    let workspace = TestWorkspace::new();
    fs::create_dir_all(workspace.path.join("one/.dam")).unwrap();
    fs::create_dir_all(workspace.path.join("two/.dam")).unwrap();

    let stopped = workspace.run(
        &[
            "--no-input",
            "sync-reservoirs",
            "--all",
            "--action",
            "invalid",
            "--force",
            "--stop-on-error",
        ],
        None,
    );
    assert!(!stopped.status.success());
    let stopped_output = String::from_utf8_lossy(&stopped.stdout);
    assert!(stopped_output.contains("Selected: 2; attempted: 1; succeeded: 0; failed: 1; not attempted: 1"));
    assert!(stopped_output.contains("Stopping after the first failed reservoir"));

    let continued = workspace.run(
        &[
            "--no-input",
            "sync-reservoirs",
            "--all",
            "--action",
            "invalid",
            "--force",
        ],
        None,
    );
    assert!(!continued.status.success());
    assert!(String::from_utf8_lossy(&continued.stdout)
        .contains("Selected: 2; attempted: 2; succeeded: 0; failed: 2; not attempted: 0"));
}

#[test]
fn merge_diff_is_read_only_and_conflicts_wait_for_interactive_approval() {
    let workspace = TestWorkspace::new();
    fs::create_dir_all(workspace.path.join(".dam/seals")).unwrap();
    fs::create_dir_all(workspace.path.join(".dam/streams")).unwrap();
    fs::create_dir_all(workspace.path.join(".dam/objects")).unwrap();
    fs::write(workspace.path.join(".dam/CURRENT"), "main").unwrap();
    fs::write(workspace.path.join(".dam/staging.json"), "[\"staged.txt\"]").unwrap();
    fs::write(workspace.path.join("staged.txt"), "unrelated staged work\n").unwrap();
    fs::write(workspace.path.join("conflict.txt"), "target workspace content\n").unwrap();

    let write_object = |contents: &[u8]| {
        let hash = format!("{:x}", sha2::Sha256::digest(contents));
        let file = fs::File::create(workspace.path.join(".dam/objects").join(&hash)).unwrap();
        let mut encoder = ZlibEncoder::new(file, Compression::default());
        encoder.write_all(contents).unwrap();
        encoder.finish().unwrap();
        hash
    };
    let base_hash = write_object(b"base\n");
    let target_hash = write_object(b"target version\n");
    let incoming_hash = write_object(b"incoming version\n");
    let retained_hash = write_object(b"inherited file\n");
    let source_only_hash = write_object(b"initial source-only file\n");
    let write_seal = |id: &str, stream: &str, hash: &str, parents: &[&str]| {
        let parent_json = serde_json::to_string(parents).unwrap();
        fs::write(
            workspace.path.join(format!(".dam/seals/{id}.json")),
            format!(
                r#"{{"id":"{id}","message":"test","timestamp":"2026-01-01T00:00:00Z","files":[{{"path":"conflict.txt","hash":"{hash}","is_dir":false}}],"stream":"{stream}","parents":{parent_json}}}"#
            ),
        )
        .unwrap();
    };
    write_seal("base", "main", &base_hash, &[]);
    let base_path = workspace.path.join(".dam/seals/base.json");
    let base_seal = fs::read_to_string(&base_path).unwrap();
    fs::write(
        &base_path,
        base_seal.replace(
            "],\"stream\"",
            &format!(",{{\"path\":\"retained.txt\",\"hash\":\"{retained_hash}\",\"is_dir\":false}}],\"stream\""),
        ),
    )
    .unwrap();
    write_seal("target", "main", &target_hash, &["base"]);
    let target_path = workspace.path.join(".dam/seals/target.json");
    let target_seal = fs::read_to_string(&target_path).unwrap();
    fs::write(
        &target_path,
        target_seal.replace(
            "],\"stream\"",
            &format!(",{{\"path\":\"source_only.txt\",\"hash\":\"{source_only_hash}\",\"is_dir\":false}}],\"stream\""),
        ),
    )
    .unwrap();
    write_seal("incoming", "feature", &incoming_hash, &["base"]);
    for (name, head) in [("main", "target"), ("feature", "incoming")] {
        fs::write(
            workspace.path.join(format!(".dam/streams/{name}")),
            format!(r#"{{"name":"{name}","owner":"test","priority":"Normal","status":"Active","created_at":"2026-01-01T00:00:00Z","latest_seal":"{head}"}}"#),
        )
        .unwrap();
    }

    let diff = workspace.run(&["merge", "into", "feature", "--diff"], None);
    assert!(diff.status.success());
    let diff_output = String::from_utf8_lossy(&diff.stdout);
    assert!(diff_output.contains("Read-only comparison"));
    assert!(diff_output.contains("main (current stream / source) ───────▶ feature (selected destination)"));
    assert!(diff_output.find("MERGE DIRECTION").unwrap() < diff_output.find("Calculating proposal").unwrap());
    assert!(diff_output.contains("no workspace files changed"));
    assert!(diff_output.contains("conflict.txt"));
    assert!(!diff_output.contains("+incoming version"));
    assert!(!diff_output.contains("retained.txt"));
    assert!(!workspace.path.join(".dam/pending_merge.json").exists());
    assert_eq!(fs::read_to_string(workspace.path.join("conflict.txt")).unwrap(), "target workspace content\n");
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(workspace.path.join(".dam/merge_workspace/current/manifest.json")).unwrap(),
    ).unwrap();
    assert_eq!(manifest["action"], "merge_current_into_destination");
    assert_eq!(manifest["current_stream"], "main");
    assert_eq!(manifest["destination_stream"], "feature");
    assert!(workspace.path.join(".dam/merge_workspace/current/diffs/conflict.txt.current.diff").is_file());
    assert!(workspace.path.join(".dam/merge_workspace/current/diffs/conflict.txt.proposal.diff").is_file());
    let current_diff = fs::read_to_string(workspace.path.join(".dam/merge_workspace/current/diffs/conflict.txt.current.diff")).unwrap();
    assert!(current_diff.contains("--- feature/conflict.txt"));
    assert!(current_diff.contains("+++ main/conflict.txt"));
    assert!(!serde_json::to_string(&manifest["files"]).unwrap().contains("retained.txt"));

    let plan = workspace.run(&["merge", "into", "feature"], None);
    assert!(plan.status.success());
    assert!(workspace.path.join(".dam/pending_merge.json").is_file());
    assert!(workspace.path.join(".dam/merge_workspace/current/manifest.json").is_file());
    assert!(fs::read_to_string(workspace.path.join(".dam/merge_workspace/current/files.txt")).unwrap().contains("1. unresolved-conflict: conflict.txt"));
    assert!(!String::from_utf8_lossy(&plan.stdout).contains("+incoming version"));
    assert_eq!(fs::read_to_string(workspace.path.join("conflict.txt")).unwrap(), "target workspace content\n");
    assert!(String::from_utf8_lossy(&plan.stdout).contains("not approved"));
    let saved_pending = fs::read(workspace.path.join(".dam/pending_merge.json")).unwrap();
    let start_another = workspace.run(&["merge", "into", "feature", "--policy", "prefer-current"], None);
    assert!(start_another.status.success());
    assert!(String::from_utf8_lossy(&start_another.stdout).contains("A merge proposal is already pending; refusing to replace it."));
    assert_eq!(fs::read(workspace.path.join(".dam/pending_merge.json")).unwrap(), saved_pending);
    let diff_while_pending = workspace.run(&["merge", "into", "feature", "--diff"], None);
    assert!(String::from_utf8_lossy(&diff_while_pending.stdout).contains("A merge proposal is already pending; refusing to replace it."));
    assert_eq!(fs::read(workspace.path.join(".dam/pending_merge.json")).unwrap(), saved_pending);

    fs::remove_file(workspace.path.join(".dam/pending_merge.json")).unwrap();
    let apply_headless = workspace.run_with_env(
        &[
            "merge",
            "into",
            "feature",
            "--policy",
            "prefer-current",
            "--gui",
        ],
        None,
        &[("DAM_SERVER_MODE", "1")],
    );
    assert!(apply_headless.status.success());
    assert!(String::from_utf8_lossy(&apply_headless.stdout)
        .contains("server mode never merges conflicting changes"));
    assert!(String::from_utf8_lossy(&apply_headless.stdout)
        .contains("GUI merge review is unavailable in server mode"));
    assert_eq!(fs::read_to_string(workspace.path.join("conflict.txt")).unwrap(), "target workspace content\n");
    assert_eq!(fs::read_to_string(workspace.path.join(".dam/staging.json")).unwrap(), "[\"staged.txt\"]");

    fs::remove_file(workspace.path.join(".dam/pending_merge.json")).unwrap();
    let replan = workspace.run(&["--no-input", "merge", "into", "feature", "--gui"], None);
    assert!(replan.status.success());
    assert!(String::from_utf8_lossy(&replan.stdout)
        .contains("GUI merge review requires a terminal user session"));
    assert!(String::from_utf8_lossy(&replan.stdout).contains("proposal remains pending"));
    fs::write(
        workspace
            .path
            .join(".dam/merge_workspace/current/proposal/source_only.txt"),
        "fixed by external reviewer\n",
    )
    .unwrap();
    fs::write(
        workspace.path.join(".dam/merge_workspace/current/proposal/conflict.txt"),
        "resolved in the GUI proposal editor\n",
    )
    .unwrap();

    let approved = workspace.run(
        &["merge", "review"],
        Some(b"refresh\n1\nlist\n1\n2\na\ny\n"),
    );
    assert!(approved.status.success());
    let approved_output = String::from_utf8_lossy(&approved.stdout);
    assert!(approved_output.contains("Final proposal changes:"));
    assert!(approved_output
        .contains("Imported edited proposal files and refreshed review diffs."));
    assert!(approved_output.contains("--- feature/conflict.txt"));
    assert!(approved_output.contains("+++ merged-proposal/conflict.txt"));
    assert_eq!(
        approved_output
            .matches("1. unresolved-conflict: conflict.txt")
            .count(),
        1
    );
    assert!(approved_output.contains("resolved-conflict: conflict.txt"));
    assert_eq!(
        fs::read_to_string(workspace.path.join("source_only.txt")).unwrap(),
        "fixed by external reviewer\n"
    );
    assert_eq!(
        fs::read_to_string(workspace.path.join("conflict.txt")).unwrap(),
        "resolved in the GUI proposal editor\n"
    );
    assert_eq!(fs::read_to_string(workspace.path.join("retained.txt")).unwrap(), "inherited file\n");
    assert_eq!(fs::read_to_string(workspace.path.join(".dam/staging.json")).unwrap(), "[\"staged.txt\"]");
    assert_eq!(fs::read_to_string(workspace.path.join(".dam/CURRENT")).unwrap(), "feature");
    let feature_meta: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(workspace.path.join(".dam/streams/feature")).unwrap(),
    )
    .unwrap();
    let merged_id = feature_meta["latest_seal"].as_str().unwrap();
    let merged_main: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(workspace.path.join(format!(".dam/seals/{merged_id}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(merged_main["stream"], "feature");
    assert_eq!(merged_main["parents"].as_array().unwrap().len(), 2);
}

#[test]
fn merge_direction_is_clear_and_merge_workspace_drain_requires_confirmation() {
    let workspace = TestWorkspace::new();
    fs::create_dir_all(workspace.path.join(".dam/merge_workspace/current/proposal")).unwrap();
    fs::write(workspace.path.join(".dam/merge_workspace/current/diff.txt"), "review diff\n").unwrap();
    fs::write(workspace.path.join(".dam/pending_merge.json"), "pending proposal\n").unwrap();

    let headless = workspace.run(&["--no-input", "drain", "merge_workspace"], None);
    assert!(headless.status.success());
    assert!(String::from_utf8_lossy(&headless.stdout).contains("Destructive merge-workspace cleanup requires an interactive confirmation"));
    assert!(workspace.path.join(".dam/merge_workspace/current/diff.txt").is_file());
    assert!(workspace.path.join(".dam/pending_merge.json").is_file());

    let server = workspace.run_with_env(
        &["drain", "merge_workspace"],
        None,
        &[("DAM_SERVER_MODE", "1")],
    );
    assert!(server.status.success());
    assert!(workspace.path.join(".dam/merge_workspace/current/diff.txt").is_file());
    assert!(workspace.path.join(".dam/pending_merge.json").is_file());

    let cancelled = workspace.run(&["drain", "merge_workspace"], Some(b"n\n"));
    assert!(cancelled.status.success());
    assert!(workspace.path.join(".dam/pending_merge.json").is_file());

    let drained = workspace.run(&["drain", "merge_workspace"], Some(b"y\n"));
    assert!(drained.status.success());
    assert!(!workspace.path.join(".dam/merge_workspace").exists());
    assert!(!workspace.path.join(".dam/pending_merge.json").exists());

}

#[test]
fn local_reservoir_collect_seal_and_restore_workflow() {
    let workspace = TestWorkspace::new();

    // Keep the interactive initialization deterministic and opt out of generating dam.toml.
    let source = workspace.run(&["source", "--name", "pipeline-fixture"], Some(b"\n\n\nn\n"));
    assert!(
        source.status.success(),
        "source failed: {}",
        String::from_utf8_lossy(&source.stderr)
    );
    assert!(workspace.path.join(".dam/config.toml").is_file());
    assert_eq!(
        fs::read_to_string(workspace.path.join(".dam/CURRENT")).unwrap(),
        "main"
    );

    fs::write(workspace.path.join("tracked.txt"), "first snapshot\n")
        .expect("fixture file should be written");

    let collect = workspace.run(&["collect", "tracked.txt"], None);
    assert!(collect.status.success());
    assert!(String::from_utf8_lossy(&collect.stdout).contains("Successfully collected 1 items"));
    let staged: Vec<String> = serde_json::from_str(
        &fs::read_to_string(workspace.path.join(".dam/staging.json")).unwrap(),
    )
    .expect("staging file should contain JSON");
    assert_eq!(staged, ["tracked.txt"]);

    let seal = workspace.run(&["seal", "pipeline snapshot"], None);
    assert!(seal.status.success());
    assert!(String::from_utf8_lossy(&seal.stdout).contains("Created seal_"));
    let seals_dir = workspace.path.join(".dam/seals");
    let seal_file = fs::read_dir(&seals_dir)
        .expect("seals directory should exist")
        .next()
        .expect("seal should be created")
        .expect("seal entry should be readable")
        .path();
    let seal_id = seal_file
        .file_stem()
        .expect("seal metadata should have a file stem")
        .to_string_lossy()
        .into_owned();
    let seal_json = fs::read_to_string(seal_file).expect("seal metadata should be readable");
    assert!(seal_json.contains("pipeline snapshot"));
    assert!(seal_json.contains("tracked.txt"));

    fs::write(workspace.path.join("tracked.txt"), "modified after snapshot\n")
        .expect("fixture file should be modified");
    let preview = workspace.run(&["apply", "--latest", "--preview"], None);
    assert!(preview.status.success());
    assert!(String::from_utf8_lossy(&preview.stdout).contains("tracked.txt"));
    assert_eq!(
        fs::read_to_string(workspace.path.join("tracked.txt")).unwrap(),
        "modified after snapshot\n",
        "preview must not modify workspace files"
    );

    let unattended_apply = workspace.run(&["--yes", "apply", "--latest"], None);
    assert!(String::from_utf8_lossy(&unattended_apply.stdout).contains("Aborted. No files were changed."));
    assert_eq!(
        fs::read_to_string(workspace.path.join("tracked.txt")).unwrap(),
        "modified after snapshot\n",
        "--yes must not bypass the changed-file overwrite safety prompt"
    );

    let global_preview = workspace.run(&["apply", "--latest-global", "--preview"], None);
    assert!(global_preview.status.success());
    assert!(String::from_utf8_lossy(&global_preview.stdout).contains("tracked.txt"));
    assert_eq!(
        fs::read_to_string(workspace.path.join("tracked.txt")).unwrap(),
        "modified after snapshot\n",
        "global preview must not modify workspace files"
    );

    let restore = workspace.run(&["apply", "--latest"], Some(b"y\n"));
    assert!(restore.status.success());
    assert_eq!(
        fs::read_to_string(workspace.path.join("tracked.txt")).unwrap(),
        "first snapshot\n"
    );

    let timestamp_mode = workspace.run(&["settings", "time_display", "utc"], None);
    assert!(timestamp_mode.status.success());
    let timeline = workspace.run(&["timeline"], None);
    assert!(timeline.status.success());
    let timeline_output = String::from_utf8_lossy(&timeline.stdout);
    assert!(timeline_output.contains("pipeline snapshot"));
    assert!(timeline_output.contains(" UTC"));

    fs::write(
        workspace.path.join(".dam/streams/alternate"),
        format!(
            r#"{{"name":"alternate","description":null,"owner":"test","priority":"Normal","status":"Active","created_at":"2026-01-01T00:00:00Z","latest_seal":"{seal_id}"}}"#
        ),
    )
    .expect("alternate stream metadata should be written");
    fs::write(workspace.path.join("tracked.txt"), "uncommitted target change\n")
        .expect("fixture file should be changed before flow");

    let declined_flow = workspace.run(&["flowinto", "alternate"], Some(b"n\n"));
    let declined_output = String::from_utf8_lossy(&declined_flow.stdout);
    assert!(declined_flow.status.success());
    assert!(
        declined_output.contains("Aborted. No files were changed."),
        "unexpected flowinto output: {declined_output}"
    );
    assert!(declined_output.contains("Flow moved to stream: alternate"));
    assert!(!declined_output.contains("Flow cancelled."));
    assert_eq!(
        fs::read_to_string(workspace.path.join(".dam/CURRENT")).unwrap(),
        "alternate",
        "declining the restore must still switch to the requested stream"
    );
    assert_eq!(
        fs::read_to_string(workspace.path.join("tracked.txt")).unwrap(),
        "uncommitted target change\n",
        "declining the restore must preserve local file contents"
    );

    let release = workspace.run(&["releases", "create", "pipeline-v1", "--latest"], None);
    assert!(release.status.success());
    let stable = workspace.run(
        &["stable", "assign", "pipeline-v1", "--stream", "main", "--latest"],
        None,
    );
    assert!(stable.status.success());

    fs::write(workspace.path.join("tracked.txt"), "changed before release apply\n")
        .expect("fixture file should be changed before release apply");
    let release_preview = workspace.run(&["apply", "--latest-release", "--preview"], None);
    assert!(release_preview.status.success());
    assert!(String::from_utf8_lossy(&release_preview.stdout).contains("tracked.txt"));
    assert_eq!(
        fs::read_to_string(workspace.path.join("tracked.txt")).unwrap(),
        "changed before release apply\n",
        "release preview must not modify workspace files"
    );

    let apply_release = workspace.run(&["apply", "--release", "pipeline-v1"], Some(b"y\n"));
    assert!(apply_release.status.success());
    assert_eq!(
        fs::read_to_string(workspace.path.join("tracked.txt")).unwrap(),
        "first snapshot\n"
    );

    fs::write(workspace.path.join("tracked.txt"), "changed before stable apply\n")
        .expect("fixture file should be changed before stable apply");
    let apply_stable = workspace.run(
        &["apply", "--stable", "pipeline-v1", "--stream", "main"],
        Some(b"y\n"),
    );
    assert!(apply_stable.status.success());
    assert_eq!(
        fs::read_to_string(workspace.path.join("tracked.txt")).unwrap(),
        "first snapshot\n"
    );

    let apply_latest_stable = workspace.run(
        &["apply", "--latest-stable", "--stream", "main"],
        None,
    );
    assert!(apply_latest_stable.status.success());
    assert!(String::from_utf8_lossy(&apply_latest_stable.stdout).contains("tracked.txt"));
    assert_eq!(
        fs::read_to_string(workspace.path.join("tracked.txt")).unwrap(),
        "first snapshot\n"
    );
}

#[test]
fn no_input_mode_never_destroys_or_switches_with_staged_work() {
    let workspace = TestWorkspace::new();
    let source = workspace.run(
        &["--no-input", "source", "--name", "headless-fixture"],
        None,
    );
    assert!(source.status.success());

    fs::create_dir_all(workspace.path.join(".dam/streams"))
        .expect("streams directory should exist");
    fs::write(
        workspace.path.join(".dam/streams/alternate"),
        r#"{"name":"alternate","owner":"test","priority":"Normal","status":"Active","created_at":"2026-01-01T00:00:00Z"}"#,
    )
    .expect("alternate stream metadata should be written");
    fs::write(workspace.path.join(".dam/staging.json"), r#"["pending.txt"]"#)
        .expect("staging should have pending work");
    fs::write(workspace.path.join("pending.txt"), "preserve me\n")
        .expect("pending file should be written");

    let flow = workspace.run(&["--no-input", "flowinto", "alternate"], None);
    assert!(flow.status.success());
    assert!(String::from_utf8_lossy(&flow.stdout).contains("Flow cancelled"));
    assert_eq!(
        fs::read_to_string(workspace.path.join(".dam/CURRENT")).unwrap(),
        "main"
    );
    assert_eq!(
        fs::read_to_string(workspace.path.join(".dam/staging.json")).unwrap(),
        r#"["pending.txt"]"#
    );

    let destroy = workspace.run(&["--no-input", "destroy"], None);
    assert!(destroy.status.success());
    assert!(workspace.path.join(".dam/config.toml").is_file());
    assert_eq!(
        fs::read_to_string(workspace.path.join("pending.txt")).unwrap(),
        "preserve me\n"
    );

    fs::create_dir_all(workspace.path.join(".dam/releases")).unwrap();
    fs::write(
        workspace.path.join(".dam/releases/test.json"),
        r#"{"name":"test","version":"test","description":null,"tags":[],"created_at":"2026-01-01T00:00:00Z","seal_id":"seal_1","stream":"main"}"#,
    )
    .unwrap();
    let release_delete = workspace.run(&["--no-input", "releases", "delete", "test"], None);
    assert!(String::from_utf8_lossy(&release_delete.stdout).contains("Aborted"));
    assert!(workspace.path.join(".dam/releases/test.json").exists());

    fs::create_dir_all(workspace.path.join(".dam/stable_versions")).unwrap();
    fs::write(
        workspace.path.join(".dam/stable_versions/test.json"),
        r#"{"version":"test","stream":"main","description":null,"created_at":"2026-01-01T00:00:00Z","seal_id":"seal_1"}"#,
    )
    .unwrap();
    let stable_remove = workspace.run(&["--no-input", "stable", "remove", "test"], None);
    assert!(String::from_utf8_lossy(&stable_remove.stdout).contains("Aborted"));
    assert!(workspace.path.join(".dam/stable_versions/test.json").exists());
}

#[test]
fn apply_release_stable_errors_and_selector_conflicts_are_safe() {
    let workspace = TestWorkspace::new();
    fs::create_dir_all(workspace.path.join(".dam/releases"))
        .expect("release directory should be created");
    fs::create_dir_all(workspace.path.join(".dam/stable_versions"))
        .expect("stable directory should be created");
    fs::create_dir_all(workspace.path.join(".dam/seals"))
        .expect("seals directory should be created");
    fs::write(workspace.path.join(".dam/CURRENT"), "main").unwrap();

    let missing_release = workspace.run(&["--no-input", "apply", "--release", "missing"], None);
    assert!(String::from_utf8_lossy(&missing_release.stdout).contains("Release 'missing' was not found"));

    let no_release_pointer = workspace.run(&["--no-input", "apply", "--latest-release"], None);
    assert!(String::from_utf8_lossy(&no_release_pointer.stdout).contains("No latest release pointer"));

    fs::write(workspace.path.join(".dam/releases/LATEST"), "gone").unwrap();
    let dangling_release = workspace.run(&["--no-input", "apply", "--latest-release"], None);
    assert!(String::from_utf8_lossy(&dangling_release.stdout).contains("Release 'gone' was not found"));

    fs::write(workspace.path.join(".dam/releases/broken.json"), "not json").unwrap();
    let malformed_release = workspace.run(&["--no-input", "apply", "--release", "broken"], None);
    assert!(String::from_utf8_lossy(&malformed_release.stdout).contains("invalid metadata"));

    fs::write(
        workspace.path.join(".dam/releases/blank-seal.json"),
        r#"{"name":"blank-seal","version":"blank-seal","description":null,"tags":[],"created_at":"2026-01-01T00:00:00Z","seal_id":" ","stream":"main"}"#,
    )
    .unwrap();
    let blank_seal = workspace.run(&["--no-input", "apply", "--release", "blank-seal"], None);
    assert!(String::from_utf8_lossy(&blank_seal.stdout).contains("does not reference a seal"));

    fs::write(
        workspace.path.join(".dam/releases/no-seal.json"),
        r#"{"name":"no-seal","version":"no-seal","description":null,"tags":[],"created_at":"2026-01-01T00:00:00Z","seal_id":"missing-seal","stream":"main"}"#,
    )
    .unwrap();
    let missing_seal = workspace.run(&["--no-input", "apply", "--release", "no-seal"], None);
    assert!(String::from_utf8_lossy(&missing_seal.stdout).contains("Seal 'missing-seal' not found"));

    fs::write(
        workspace.path.join(".dam/stable_versions/v1.json"),
        r#"{"version":"v1","stream":"other","description":null,"created_at":"2026-01-01T00:00:00Z","seal_id":"seal_1"}"#,
    )
    .unwrap();
    let wrong_stream = workspace.run(
        &["--no-input", "apply", "--stable", "v1", "--stream", "main"],
        None,
    );
    assert!(String::from_utf8_lossy(&wrong_stream.stdout).contains("belongs to stream 'other'"));

    let missing_stable = workspace.run(
        &["--no-input", "apply", "--stable", "missing", "--stream", "main"],
        None,
    );
    assert!(String::from_utf8_lossy(&missing_stable.stdout).contains("Stable version 'missing' was not found"));

    fs::write(workspace.path.join(".dam/stable_versions/broken.json"), "not json").unwrap();
    let malformed_stable = workspace.run(
        &["--no-input", "apply", "--stable", "broken", "--stream", "main"],
        None,
    );
    assert!(String::from_utf8_lossy(&malformed_stable.stdout).contains("invalid metadata"));

    fs::write(
        workspace.path.join(".dam/stable_versions/blank-seal.json"),
        r#"{"version":"blank-seal","stream":"main","description":null,"created_at":"2026-01-01T00:00:00Z","seal_id":" "}"#,
    )
    .unwrap();
    let blank_stable_seal = workspace.run(
        &["--no-input", "apply", "--stable", "blank-seal", "--stream", "main"],
        None,
    );
    assert!(String::from_utf8_lossy(&blank_stable_seal.stdout).contains("does not reference a seal"));

    let missing_latest_stable = workspace.run(
        &["--no-input", "apply", "--latest-stable", "--stream", "main"],
        None,
    );
    assert!(String::from_utf8_lossy(&missing_latest_stable.stdout).contains("No latest stable version"));

    fs::write(workspace.path.join(".dam/stable_versions/latest-main.txt"), "deleted").unwrap();
    let dangling_latest_stable = workspace.run(
        &["--no-input", "apply", "--latest-stable", "--stream", "main"],
        None,
    );
    assert!(String::from_utf8_lossy(&dangling_latest_stable.stdout).contains("Stable version 'deleted' was not found"));

    let stream_without_stable = workspace.run(&["--no-input", "apply", "--stream", "main"], None);
    assert!(String::from_utf8_lossy(&stream_without_stable.stdout).contains("--stream can only be used"));

    let conflict = workspace.run(
        &["--no-input", "apply", "--release", "x", "--stable", "y"],
        None,
    );
    assert!(!conflict.status.success());
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("cannot be used with"));
}

#[test]
fn project_export_overwrites_archive_and_roundtrips_portable_dam_workspace_state() {
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use sha2::Digest;

    let source = TestWorkspace::new();
    fs::create_dir_all(source.path.join("src")).unwrap();
    fs::create_dir_all(source.path.join(".dam/seals")).unwrap();
    fs::create_dir_all(source.path.join(".dam/objects")).unwrap();
    fs::create_dir_all(source.path.join(".dam/streams")).unwrap();
    fs::create_dir_all(source.path.join(".dam/releases")).unwrap();
    fs::create_dir_all(source.path.join(".dam/stable_versions")).unwrap();
    fs::write(source.path.join(".dam/CURRENT"), "main").unwrap();
    fs::write(
        source.path.join(".dam/config.toml"),
        "[reservoir]\nversion = \"0.7.0\"\ntype = \"native\"\nname = \"portable-demo\"\ngithub_repo = \"team/portable-demo\"\ngithub_cred_alias = \"do-not-export\"\npurities_overrides_impurities = true\nserver_mode = true\ntime_display = \"utc\"\n",
    )
    .unwrap();
    fs::write(
        source.path.join("dam.toml"),
        r#"[project]
name = "portable-demo"
provider = "custom"
description = "portable configuration"

[setup]
commands = []

[profiles.full]
description = "Full export"
include = [
    "src/",
]
exclude = []
streams = ["main"]
"#,
    )
    .unwrap();
    fs::write(source.path.join("src/code.txt"), "first exported version\n").unwrap();
    fs::write(source.path.join("ignored.txt"), "must not export\n").unwrap();

    let content = b"portable source object";
    let hash = format!("{:x}", sha2::Sha256::digest(content));
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(content).unwrap();
    fs::write(source.path.join(".dam/objects").join(&hash), encoder.finish().unwrap()).unwrap();
    let seal = serde_json::json!({
        "id": "seal_portable",
        "message": "portable snapshot",
        "timestamp": "2026-12-24T00:00:00Z",
        "files": [{"path": "src/code.txt", "hash": hash, "is_dir": false}, {"path": "ignored.txt", "hash": "f".repeat(64), "is_dir": false}],
        "stream": "main",
        "parents": []
    });
    fs::write(
        source.path.join(".dam/seals/seal_portable.json"),
        serde_json::to_vec_pretty(&seal).unwrap(),
    )
    .unwrap();
    fs::write(
        source.path.join(".dam/streams/main"),
        r#"{"name":"main","owner":"tester","priority":"High","status":"Active","created_at":"2026-12-24T00:00:00Z","latest_seal":"seal_portable"}"#,
    )
    .unwrap();
    fs::write(
        source.path.join(".dam/releases/v1.json"),
        r#"{"name":"v1","version":"v1","description":null,"tags":[],"created_at":"2026-12-24T00:00:00Z","seal_id":"seal_portable","stream":"main"}"#,
    )
    .unwrap();
    fs::write(
        source.path.join(".dam/stable_versions/v1.json"),
        r#"{"version":"v1","stream":"main","description":null,"created_at":"2026-12-24T00:00:00Z","seal_id":"seal_portable"}"#,
    )
    .unwrap();

    let first = source.run(&["--no-input", "export", "project", "PROJECT"], None);
    assert!(first.status.success());
    assert!(source.path.join("PROJECT.dam").is_file());

    fs::write(source.path.join("src/code.txt"), "replacement exported version\n").unwrap();
    let overwrite = source.run(&["--no-input", "export", "project", "PROJECT"], None);
    assert!(overwrite.status.success(), "{}", String::from_utf8_lossy(&overwrite.stdout));

    let file = fs::File::open(source.path.join("PROJECT.dam")).unwrap();
    let mut zip = zip::ZipArchive::new(file).unwrap();
    let metadata: serde_json::Value = {
        let mut reader = zip.by_name("metadata.json").unwrap();
        serde_json::from_reader(&mut reader).unwrap()
    };
    assert_eq!(metadata["payload_compression"], "zstd");
    assert_eq!(metadata["archive_version"], 2);
    let mut compressed = Vec::new();
    zip.by_name("payload.zst").unwrap().read_to_end(&mut compressed).unwrap();
    let payload = zstd::stream::decode_all(std::io::Cursor::new(compressed)).unwrap();
    let mut tar = tar::Archive::new(std::io::Cursor::new(payload));
    let names: Vec<String> = tar
        .entries()
        .unwrap()
        .map(|entry| entry.unwrap().path().unwrap().to_string_lossy().into_owned())
        .collect();
    assert!(names.contains(&"dam.toml".to_string()));
    assert!(names.contains(&".dam/config.toml".to_string()));
    assert!(names.contains(&".dam/CURRENT".to_string()));
    assert!(names.contains(&".dam/seals/seal_portable.json".to_string()));
    assert!(names.contains(&format!(".dam/objects/{hash}")));
    assert!(names.contains(&".dam/releases/v1.json".to_string()));
    assert!(names.contains(&".dam/stable_versions/v1.json".to_string()));
    assert!(!names.contains(&"PROJECT.dam".to_string()));
    assert!(!names.contains(&"ignored.txt".to_string()));
    drop(metadata);

    let archive_inspection = source.run(&["inspect", "--archive", "PROJECT.dam", "--limit", "10"], None);
    assert!(archive_inspection.status.success(), "{}", String::from_utf8_lossy(&archive_inspection.stdout));
    let archive_output = String::from_utf8_lossy(&archive_inspection.stdout);
    assert!(archive_output.contains("DAM PROJECT ARCHIVE INSPECTION"), "{archive_output}");
    assert!(archive_output.contains("Project Name"), "{archive_output}");
    assert!(archive_output.contains("Portable Reservoir"), "{archive_output}");
    assert!(archive_output.contains("Repository"), "{archive_output}");
    assert!(archive_output.contains("Portable DAM State"), "{archive_output}");
    assert!(archive_output.contains("Project Files"), "{archive_output}");

    let imported = TestWorkspace::new();
    let archive_path = source.path.join("PROJECT.dam");
    let archive_arg = archive_path.to_string_lossy().into_owned();
    let result = imported.run(&["--no-input", "import", &archive_arg], None);
    assert!(result.status.success(), "stdout: {}\nstderr: {}", String::from_utf8_lossy(&result.stdout), String::from_utf8_lossy(&result.stderr));
    let imported_root = imported.path.join("portable-demo");
    assert_eq!(fs::read_to_string(imported_root.join("src/code.txt")).unwrap(), "replacement exported version\n");
    assert!(imported_root.join("dam.toml").is_file());
    assert!(imported_root.join(".dam/seals/seal_portable.json").is_file());
    assert!(imported_root.join(format!(".dam/objects/{hash}")).is_file());
    assert!(imported_root.join(".dam/releases/v1.json").is_file());
    assert!(imported_root.join(".dam/stable_versions/v1.json").is_file());
    let config = fs::read_to_string(imported_root.join(".dam/config.toml")).unwrap();
    assert!(config.contains("github_repo = \"team/portable-demo\""));
    assert!(config.contains("purities_overrides_impurities = true"));
    assert!(!config.contains("do-not-export"));
    assert!(!config.contains("server_mode"));
    assert!(!config.contains("time_display"));
}

#[test]
fn apply_rejects_unsafe_paths_and_corrupt_objects_before_writing() {
    let workspace = TestWorkspace::new();
    fs::create_dir_all(workspace.path.join(".dam/seals")).unwrap();
    fs::create_dir_all(workspace.path.join(".dam/objects")).unwrap();
    let outside = workspace.path.parent().unwrap().join(format!(
        "dam-outside-{}-{}.txt",
        std::process::id(),
        NEXT_WORKSPACE_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let traversal_seal = format!(
        r#"{{"id":"seal_traversal","message":"bad path","timestamp":"2026-01-01T00:00:00Z","files":[{{"path":"../{}","hash":"dir","is_dir":true}}],"stream":"main","parents":[]}}"#,
        outside.file_name().unwrap().to_string_lossy()
    );
    fs::write(workspace.path.join(".dam/seals/seal_traversal.json"), traversal_seal).unwrap();
    let traversal = workspace.run(&["--no-input", "apply", "seal_traversal"], None);
    assert!(String::from_utf8_lossy(&traversal.stdout).contains("unsafe path"));
    assert!(!outside.exists());

    let dam_meta_seal = r#"{"id":"seal_meta","message":"bad path","timestamp":"2026-01-01T00:00:00Z","files":[{"path":".dam/config.toml","hash":"dir","is_dir":true}],"stream":"main","parents":[]}"#;
    fs::write(workspace.path.join(".dam/seals/seal_meta.json"), dam_meta_seal).unwrap();
    let metadata_target = workspace.run(&["--no-input", "apply", "seal_meta"], None);
    assert!(String::from_utf8_lossy(&metadata_target.stdout).contains("refusing to overwrite DAM metadata"));

    let hash = "0".repeat(64);
    let object_file = fs::File::create(workspace.path.join(".dam/objects").join(&hash)).unwrap();
    let mut encoder = flate2::write::ZlibEncoder::new(object_file, flate2::Compression::default());
    encoder.write_all(b"tampered object contents").unwrap();
    encoder.finish().unwrap();
    let corrupt_object_seal = format!(
        r#"{{"id":"seal_corrupt","message":"bad object","timestamp":"2026-01-01T00:00:00Z","files":[{{"path":"must-not-write.txt","hash":"{hash}","is_dir":false}}],"stream":"main","parents":[]}}"#
    );
    fs::write(workspace.path.join(".dam/seals/seal_corrupt.json"), corrupt_object_seal).unwrap();
    let corrupt = workspace.run(&["--no-input", "apply", "seal_corrupt"], None);
    assert!(String::from_utf8_lossy(&corrupt.stdout).contains("object hash verification failed"));
    assert!(!workspace.path.join("must-not-write.txt").exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside_dir = workspace.path.parent().unwrap().join(format!(
            "dam-outside-dir-{}-{}",
            std::process::id(),
            NEXT_WORKSPACE_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&outside_dir).unwrap();
        symlink(&outside_dir, workspace.path.join("escape")).unwrap();
        let symlink_seal = r#"{"id":"seal_symlink","message":"bad path","timestamp":"2026-01-01T00:00:00Z","files":[{"path":"escape/pwned.txt","hash":"dir","is_dir":true}],"stream":"main","parents":[]}"#;
        fs::write(workspace.path.join(".dam/seals/seal_symlink.json"), symlink_seal).unwrap();
        let symlink_result = workspace.run(&["--no-input", "apply", "seal_symlink"], None);
        assert!(String::from_utf8_lossy(&symlink_result.stdout).contains("resolves outside the workspace"));
        assert!(!outside_dir.join("pwned.txt").exists());
        fs::remove_dir_all(outside_dir).unwrap();
    }
    let _ = fs::remove_file(outside);
}

#[test]
fn headless_credential_creation_requires_explicit_secure_inputs() {
    let workspace = TestWorkspace::new();
    let result = workspace.run(&["--no-input", "creds", "create"], None);
    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains("requires --alias"));
    assert!(!workspace.path.join(".damconfig/vault.bin").exists());

    let secret_file = workspace.path.join("credential.secret");
    let password_file = workspace.path.join("vault-password.secret");
    fs::write(&secret_file, "test-api-token\n").unwrap();
    fs::write(&password_file, "a-strong-vault-password\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&secret_file, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(&password_file, fs::Permissions::from_mode(0o600)).unwrap();
    }

    let created = workspace.run_with_env(
        &[
            "--no-input",
            "creds",
            "create",
            "--alias",
            "ci-token",
            "--type",
            "generic",
            "--secret-file",
            secret_file.to_str().unwrap(),
        ],
        None,
        &[("DAM_VAULT_PASSWORD_FILE", password_file.to_str().unwrap())],
    );
    assert!(created.status.success());
    assert!(String::from_utf8_lossy(&created.stdout).contains("Encrypted Vault"));
    let vault = workspace.path.join(".damconfig/vault.bin");
    assert!(vault.is_file(), "headless credentials must go to the vault");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&vault).unwrap().permissions().mode() & 0o777, 0o600);
    }
    assert!(!fs::read(vault).unwrap().windows(14).any(|window| window == b"test-api-token"));
}

#[test]
fn seal_list_shows_only_seals_owned_by_the_current_stream() {
    let workspace = TestWorkspace::new();
    let seals_dir = workspace.path.join(".dam/seals");
    fs::create_dir_all(&seals_dir).unwrap();
    fs::create_dir_all(workspace.path.join(".dam/streams")).unwrap();
    fs::write(workspace.path.join(".dam/CURRENT"), "feature\n").unwrap();

    let seals = [
        (
            "main-seal",
            "main history",
            "main",
            "2026-12-22T00:00:00Z",
            vec![],
        ),
        (
            "feature-first",
            "feature first",
            "feature",
            "2026-12-23T00:00:00Z",
            vec!["main-seal"],
        ),
        (
            "feature-latest",
            "feature latest",
            "feature",
            "2026-12-24T00:00:00Z",
            vec!["feature-first"],
        ),
    ];
    for (id, message, stream, timestamp, parents) in seals {
        let seal = serde_json::json!({
            "id": id,
            "message": message,
            "timestamp": timestamp,
            "files": [],
            "stream": stream,
            "parents": parents,
        });
        fs::write(
            seals_dir.join(format!("{id}.json")),
            serde_json::to_vec_pretty(&seal).unwrap(),
        )
        .unwrap();
    }
    fs::write(
        workspace.path.join(".dam/streams/feature"),
        r#"{"name":"feature","owner":"tester","priority":"Normal","status":"Active","created_at":"2026-12-24T00:00:00Z","latest_seal":"feature-latest"}"#,
    )
    .unwrap();

    let result = workspace.run(&["--no-input", "seal", "--list", "2"], None);
    assert!(result.status.success());
    let output = String::from_utf8_lossy(&result.stdout);
    assert!(output.contains("feature-latest"), "{output}");
    assert!(output.contains("feature-first"), "{output}");
    assert!(
        !output.lines().any(|line| line.contains("| \"main history\"")),
        "other-stream seals must not appear as list entries: {output}"
    );

    let global = workspace.run(&["--no-input", "seal", "--list-global", "2"], None);
    assert!(global.status.success());
    let global_output = String::from_utf8_lossy(&global.stdout);
    let latest_position = global_output.find("feature-latest").unwrap();
    let first_position = global_output.find("feature-first").unwrap();
    assert!(latest_position < first_position);
    assert!(global_output.contains("stream: 'feature'"), "{global_output}");
    assert!(
        !global_output.contains("| stream: 'main'"),
        "the older main seal should fall beyond the two-seal limit: {global_output}"
    );
}

#[test]
fn apply_creates_compressed_hashed_emergency_backup_and_recover_restores_it() {
    let workspace = TestWorkspace::new();
    fs::create_dir_all(workspace.path.join(".dam/seals")).unwrap();
    fs::create_dir_all(workspace.path.join(".dam/objects")).unwrap();
    fs::create_dir_all(workspace.path.join(".dam/streams")).unwrap();
    fs::write(workspace.path.join(".dam/CURRENT"), "main").unwrap();
    fs::write(workspace.path.join(".dam/staging.json"), "[]").unwrap();
    fs::write(workspace.path.join(".dam/config.toml"), "[reservoir]\n").unwrap();

    let previous_contents = b"valuable unsealed local contents\n";
    fs::write(workspace.path.join("document.txt"), previous_contents).unwrap();
    let replacement = b"contents from the selected seal\n";
    let hash = format!("{:x}", sha2::Sha256::digest(replacement));
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(replacement).unwrap();
    fs::write(workspace.path.join(".dam/objects").join(&hash), encoder.finish().unwrap()).unwrap();
    let seal = serde_json::json!({
        "id": "seal_backup_test",
        "message": "replacement",
        "timestamp": "2026-12-25T00:00:00Z",
        "files": [{"path": "document.txt", "hash": hash, "is_dir": false}],
        "stream": "main",
        "parents": []
    });
    fs::write(
        workspace.path.join(".dam/seals/seal_backup_test.json"),
        serde_json::to_vec_pretty(&seal).unwrap(),
    )
    .unwrap();

    let applied = workspace.run(&["apply", "seal_backup_test"], Some(b"y\n"));
    assert!(applied.status.success());
    assert_eq!(fs::read(workspace.path.join("document.txt")).unwrap(), replacement);

    let listing = workspace.run(&["recover", "--list"], None);
    assert!(listing.status.success());
    let listing_text = String::from_utf8_lossy(&listing.stdout);
    let backup_id = listing_text
        .split_whitespace()
        .find(|word| word.starts_with("backup_"))
        .expect("overwrite should create a recoverable backup")
        .to_string();
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(
            workspace
                .path
                .join(".dam/emergency_backups")
                .join(&backup_id)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let backup_hash = manifest["files"][0]["sha256"].as_str().unwrap();
    let blob = fs::read(
        workspace
            .path
            .join(".dam/emergency_backups")
            .join(&backup_id)
            .join("objects")
            .join(format!("{backup_hash}.z")),
    )
    .unwrap();
    let mut decoder = flate2::read::ZlibDecoder::new(blob.as_slice());
    let mut recovered_bytes = Vec::new();
    decoder.read_to_end(&mut recovered_bytes).unwrap();
    assert_eq!(recovered_bytes, previous_contents);
    assert_eq!(format!("{:x}", sha2::Sha256::digest(&recovered_bytes)), backup_hash);

    fs::write(workspace.path.join("document.txt"), b"later edits\n").unwrap();
    let recovered = workspace.run(&["recover", &backup_id], Some(b"y\n"));
    assert!(recovered.status.success());
    assert_eq!(fs::read(workspace.path.join("document.txt")).unwrap(), previous_contents);
}

#[test]
fn inspect_full_and_timeline_graph_show_rich_history() {
    let workspace = TestWorkspace::new();
    fs::create_dir_all(workspace.path.join(".dam/seals")).unwrap();
    fs::create_dir_all(workspace.path.join(".dam/streams")).unwrap();
    fs::create_dir_all(workspace.path.join(".dam/releases")).unwrap();
    fs::create_dir_all(workspace.path.join(".dam/stable_versions")).unwrap();
    fs::write(workspace.path.join(".dam/CURRENT"), "main").unwrap();
    fs::write(workspace.path.join(".dam/staging.json"), r#"["src/main.rs","src/lib.rs"]"#).unwrap();
    fs::write(workspace.path.join(".purities"), "src/\n").unwrap();
    fs::write(workspace.path.join(".impurities"), "build/\n*.secret\n").unwrap();
    fs::create_dir_all(workspace.path.join("src")).unwrap();
    fs::create_dir_all(workspace.path.join("build")).unwrap();
    fs::write(workspace.path.join("src/main.rs"), "main\n").unwrap();
    fs::write(workspace.path.join("src/lib.rs"), "lib\n").unwrap();
    fs::write(workspace.path.join("build/output.js"), "generated\n").unwrap();

    let seals = [
        ("root", "root", "main", Vec::<String>::new()),
        ("main_branch", "main branch", "main", vec!["root".to_string()]),
        ("feature_branch", "feature branch", "feature", vec!["root".to_string()]),
        ("merge_node", "merge branch", "main", vec!["main_branch".to_string(), "feature_branch".to_string()]),
    ];
    for (id, message, stream, parents) in seals {
        let seal = serde_json::json!({
            "id": id,
            "message": message,
            "timestamp": "2026-12-25T00:00:00Z",
            "files": [{"path": "src/main.rs", "hash": "0".repeat(64), "is_dir": false}],
            "stream": stream,
            "parents": parents
        });
        fs::write(workspace.path.join(".dam/seals").join(format!("{id}.json")), serde_json::to_vec_pretty(&seal).unwrap()).unwrap();
    }
    fs::write(workspace.path.join(".dam/streams/main"), r#"{"name":"main","owner":"tester","priority":"High","status":"Active","created_at":"2026-12-25T00:00:00Z","latest_seal":"merge_node"}"#).unwrap();
    fs::write(workspace.path.join(".dam/streams/feature"), r#"{"name":"feature","owner":"tester","priority":"Normal","status":"Active","created_at":"2026-12-25T00:00:00Z","latest_seal":"feature_branch"}"#).unwrap();

    let inspect = workspace.run(&["inspect", "--full", "--limit", "5"], None);
    assert!(inspect.status.success());
    let inspect_output = String::from_utf8_lossy(&inspect.stdout);
    assert!(inspect_output.contains("Reservoir Summary:"), "{inspect_output}");
    assert!(inspect_output.contains("Workspace Inventory:"), "{inspect_output}");
    assert!(inspect_output.contains("Latest Seal for 'main':"), "{inspect_output}");
    assert!(inspect_output.contains("Ignored Workspace Files:"), "{inspect_output}");

    let graph = workspace.run(&["timeline", "--graph", "--mode", "full"], None);
    assert!(graph.status.success());
    let graph_output = String::from_utf8_lossy(&graph.stdout);
    assert!(graph_output.contains("[MERGE 2 parents]"), "{graph_output}");
    assert!(graph_output.contains("[DIVERGED:"), "{graph_output}");
    assert!(graph_output.contains("parent main_branch"), "{graph_output}");
    assert!(graph_output.contains("Summary:"), "{graph_output}");

    let compact = workspace.run(&["timeline", "--graph", "--mode", "compact", "--limit", "2", "--stream", "main"], None);
    assert!(compact.status.success());
    let compact_output = String::from_utf8_lossy(&compact.stdout);
    assert!(compact_output.contains("Compact"), "{compact_output}");
    assert!(compact_output.contains("merge_node") || compact_output.contains("main_branch"), "{compact_output}");

    let lanes = workspace.run(&["timeline", "--graph", "--mode", "lanes", "--stream", "main", "--stream", "feature", "--limit", "4"], None);
    assert!(lanes.status.success());
    let lanes_output = String::from_utf8_lossy(&lanes.stdout);
    assert!(lanes_output.contains("Stream Lanes"), "{lanes_output}");
    assert!(lanes_output.contains("main"), "{lanes_output}");
    assert!(lanes_output.contains("feature"), "{lanes_output}");

    let normal = workspace.run(&["timeline", "--limit", "1"], None);
    assert!(normal.status.success());
    let normal_output = String::from_utf8_lossy(&normal.stdout);
    assert!(normal_output.contains("seal(s) shown"), "{normal_output}");
}
