use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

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
    assert!(String::from_utf8_lossy(&read_timezone.stdout).contains("utc"));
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
    assert!(declined_output.contains("Flow cancelled."));
    assert!(!declined_output.contains("Flow successfully moved to stream: alternate"));
    assert_eq!(
        fs::read_to_string(workspace.path.join(".dam/CURRENT")).unwrap(),
        "main",
        "declining the restore must keep the original stream active"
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
