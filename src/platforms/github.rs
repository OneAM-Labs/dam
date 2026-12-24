use super::{PullRequestInfo, SyncProvider};
use crate::commands::base_commands::settings::{get_toml_val, set_toml_val};
use crate::commands::seal::{FileEntry, Seal};
use crate::core::credentials::{Credential, get_credential, load_aliases, save_credential};
use base64::{Engine as _, engine::general_purpose};
use chrono::Utc;
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

const MAX_BLOB_BYTES: usize = 100 * 1024 * 1024; // GitHub hard limit
const WARN_BLOB_BYTES: usize = 50 * 1024 * 1024;
const MAX_ATTEMPTS: u32 = 6;
const TREE_CHUNK_START: usize = 400;
const TREE_CHUNK_MIN: usize = 25;
const BLOB_CACHE_PATH: &str = ".dam/push_blob_cache.json";
const PULL_BLOB_CACHE_PATH: &str = ".dam/pull_blob_cache.json";
const BLOB_CONCURRENCY: usize = 6;

fn normalize_git_path(path: &str) -> String {
    let mut normalized = path.replace('\\', "/");
    while let Some(stripped) = normalized.strip_prefix("./") {
        normalized = stripped.to_string();
    }
    normalized.trim_start_matches('/').to_string()
}

fn is_empty_repo_status(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::CONFLICT
}

fn is_retryable_post_status(
    status: reqwest::StatusCode,
    hard_rate_limit: bool,
    retry_after: Option<u64>,
    body: &str,
) -> bool {
    !hard_rate_limit
        && (status == reqwest::StatusCode::CONFLICT
            || status == reqwest::StatusCode::TOO_MANY_REQUESTS
            || status.is_server_error()
            || (status == reqwest::StatusCode::FORBIDDEN
                && (retry_after.is_some() || body.to_lowercase().contains("rate limit"))))
}

fn has_scope(scopes: &str, wanted: &str) -> bool {
    scopes.split(',').any(|scope| scope.trim() == wanted)
}

/// What GitHub told us about a failed request. Headers are absent for some token types.
#[derive(Default)]
struct FailureInfo<'a> {
    status: u16,
    path: &'a str,
    body: &'a str,
    /// X-OAuth-Scopes: sent for classic and OAuth tokens only.
    scopes: Option<&'a str>,
    /// X-Accepted-GitHub-Permissions: what the endpoint needs, not what the token has.
    needed: Option<&'a str>,
    sso: Option<&'a str>,
    rate_remaining: Option<&'a str>,
}

/// Turns a GitHub error into a likely cause and fix. Returns None when there is nothing useful to add.
fn diagnose_failure(info: &FailureInfo) -> Option<String> {
    let body = info.body.to_lowercase();
    let release = info.path.contains("/releases");
    let tree = info.path.ends_with("/git/trees");
    let mut hints: Vec<String> = Vec::new();

    match info.status {
        401 => hints.push("The token is invalid, expired or revoked. Create a new one and update github_cred_alias in .dam/config.toml.".into()),
        403 | 429 if info.rate_remaining == Some("0") || body.contains("rate limit") => {
            hints.push("GitHub rate limit reached. Wait a while, then run the command again.".into())
        }
        403 if info.sso.is_some() => {
            hints.push("The organization requires SSO. Authorize this token for it in GitHub's token settings.".into())
        }
        403 | 404 => {
            match info.scopes {
                Some(scopes) if !has_scope(scopes, "repo") && !has_scope(scopes, "public_repo") => {
                    hints.push("This token has neither the 'repo' nor the 'public_repo' scope.".into())
                }
                Some(scopes) if tree && !has_scope(scopes, "workflow") => {
                    hints.push("The token has no 'workflow' scope. If this push adds or changes .github/workflows/ files, that is the likely cause.".into())
                }
                Some(_) => hints.push("Check the repository name and that your account can write to it.".into()),
                None => hints.push("Check that the token includes this repository with Contents: Read and write (plus Workflows: Read and write for .github/workflows/ files).".into()),
            }
            if let Some(needed) = info.needed {
                hints.push(format!("GitHub says this request accepts: {}.", needed));
            }
            if release {
                hints.push("Releases need Contents write access. A release that points at workflow changes can need workflow permission too.".into());
            }
        }
        409 if body.contains("repository rule") => {
            hints.push("A repository rule blocked this write. Check Settings > Rules.".into())
        }
        422 if release && body.contains("already_exists") => {
            hints.push("A release already uses this tag. Choose another version.".into())
        }
        422 if release && body.contains("target_commitish") => {
            hints.push("The release's target stream was not found on GitHub. Push the stream first.".into())
        }
        422 if body.contains("protected branch") || body.contains("repository rule") => {
            hints.push("Branch protection or a repository rule blocked this write.".into())
        }
        _ => {}
    }

    (!hints.is_empty()).then(|| format!("Likely cause: {}", hints.join("\n")))
}

fn is_dam_internal_path(path: &str) -> bool {
    path.starts_with(".dam/") || path == ".dam_keep"
}

fn should_delete_remote_path(path: &str, active_paths: &HashSet<String>) -> bool {
    !active_paths.contains(path) && !is_dam_internal_path(path)
}

fn format_post_failure(label: &str, status: reqwest::StatusCode, detail: &str) -> String {
    if status == reqwest::StatusCode::NOT_FOUND && label == "tree creation" {
        format!(
            "{} failed (GitHub returned 404; this is not retried as a transient error):\n{}.\nVerify that the selected token can write repository contents and, when this push includes .github/workflows/, has the required workflow permission. Also verify that GitHub can read the supplied base tree and blob IDs.",
            label, detail
        )
    } else {
        format!("{} failed:\n{}", label, detail)
    }
}

fn extract_commit_tree_sha(commit: &serde_json::Value) -> Option<&str> {
    commit
        .get("commit")
        .and_then(|c| c.get("tree"))
        .and_then(|t| t.get("sha"))
        .and_then(|s| s.as_str())
}

fn extract_commit_head_shas(commits: &[serde_json::Value]) -> Option<(String, String)> {
    let head = commits.first()?;
    let commit_sha = head.get("sha")?.as_str()?;
    let tree_sha = extract_commit_tree_sha(head)?;
    Some((commit_sha.to_string(), tree_sha.to_string()))
}

fn is_dam_bootstrap_commit(commit: &serde_json::Value) -> bool {
    commit
        .pointer("/commit/message")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|message| message.trim() == "Initialize DAM Reservoir")
}

fn remote_seal_id(commit: &serde_json::Value) -> Option<String> {
    if is_dam_bootstrap_commit(commit) {
        return None;
    }
    let message = commit.pointer("/commit/message")?.as_str().unwrap_or("");
    let sha = commit.get("sha")?.as_str().unwrap_or("");
    Some(
        GitHubSync::extract_dam_seal_id(message)
            .map(|id| id.trim().trim_matches('"').to_string())
            .unwrap_or_else(|| format!("seal_git_{}", &sha[..sha.len().min(8)])),
    )
}

fn count_local_seal_chain(latest: Option<String>) -> Vec<String> {
    let mut chain = Vec::new();
    let mut next = latest;
    let mut visited = HashSet::new();
    while let Some(id) = next {
        if !visited.insert(id.clone()) {
            eprintln!("Warning: cycle detected in local seal history at '{}'.", id);
            break;
        }
        let path = format!(".dam/seals/{}.json", id);
        let seal = fs::read_to_string(&path)
            .ok()
            .and_then(|content| serde_json::from_str::<Seal>(&content).ok());
        let Some(seal) = seal.filter(|seal| seal.id == id) else {
            eprintln!("Warning: stream points to missing or invalid seal '{}'; excluding it from sync counts.", id);
            break;
        };
        next = seal.parents.first().cloned();
        chain.push(id);
    }
    chain
}

fn is_diverged_history(has_valid_local_head: bool, remote_contains_local_head: bool) -> bool {
    has_valid_local_head && !remote_contains_local_head
}

fn pull_reached_local_ancestor(seal_id: &str, local_chain: &[String]) -> bool {
    local_chain.iter().any(|local_id| local_id == seal_id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DivergentTimelineChoice {
    Remote,
    Local,
}

fn parse_divergent_timeline_choice(input: &str) -> Option<DivergentTimelineChoice> {
    match input.trim() {
        "1" => Some(DivergentTimelineChoice::Remote),
        "2" => Some(DivergentTimelineChoice::Local),
        _ => None,
    }
}

fn choose_divergent_timeline(
    stream: &str,
    remote_id: &str,
    local_id: &str,
) -> DivergentTimelineChoice {
    if !crate::prompts::can_prompt() {
        println!("Interactive timeline selection is unavailable; keeping local seal '{}' active.", local_id);
        println!("Use an interactive terminal to choose the remote timeline, or pass --force to select it explicitly.");
        return DivergentTimelineChoice::Local;
    }

    println!("\n⚠️  DIVERGENT TIMELINES DETECTED!");
    println!("Both your local machine and GitHub have new, un-shared seals.");
    println!("All remote seals and files have been safely downloaded to your reservoir.");
    println!("Which seal do you want to set as the active latest seal for stream '{}' ?", stream);
    println!("  [1] Remote Latest: {} (Use GitHub's timeline)", remote_id);
    println!("  [2] Local Latest:  {} (Keep your local timeline)", local_id);

    loop {
        print!("\nEnter your choice (1 or 2): ");
        let _ = io::stdout().flush();
        let mut choice = String::new();
        match crate::prompts::read_line(&mut choice) {
            Ok(0) | Err(_) => {
                println!("Could not read your choice; keeping the local timeline active.");
                return DivergentTimelineChoice::Local;
            }
            Ok(_) => {}
        }
        match parse_divergent_timeline_choice(&choice) {
            Some(DivergentTimelineChoice::Remote) => {
                println!("✓ The remote timeline will become active.");
                println!("  Your previous local seal '{}' remains saved in .dam/seals/.", local_id);
                return DivergentTimelineChoice::Remote;
            }
            Some(DivergentTimelineChoice::Local) => {
                println!("✓ Kept the active stream pointer at Local Latest ({}).", local_id);
                println!("  The downloaded remote seal '{}' remains saved in .dam/seals/ if you need it later.", remote_id);
                return DivergentTimelineChoice::Local;
            }
            None => println!("Please enter 1 for the remote timeline or 2 for the local timeline."),
        }
    }
}

fn classify_file_diff(
    local_files: &HashMap<String, String>,
    remote_files: &HashMap<String, String>,
    blob_cache: &HashMap<String, String>,
) -> Vec<(char, String)> {
    let mut changes = Vec::new();
    for (path, local_hash) in local_files {
        match remote_files.get(path) {
            None => changes.push(('+', path.clone())),
            Some(remote_sha) if blob_cache.get(local_hash) != Some(remote_sha) => {
                changes.push(('~', path.clone()))
            }
            Some(_) => {}
        }
    }
    changes.extend(
        remote_files
            .keys()
            .filter(|path| !local_files.contains_key(*path))
            .map(|path| ('-', path.clone())),
    );
    changes.sort_by(|a, b| a.1.cmp(&b.1));
    changes
}

/// Deduplicates files to upload by content hash and skips entries already in the repo's blob cache.
fn collect_unique_upload_hashes(
    files: &[FileEntry],
    blob_cache: &HashMap<String, String>,
) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    let mut targets = Vec::new();
    for f in files {
        if blob_cache.contains_key(&f.hash) {
            continue;
        }
        if seen.insert(f.hash.clone()) {
            targets.push((f.hash.clone(), normalize_git_path(&f.path)));
        }
    }
    targets
}

/// Deduplicates remote blob SHAs and skips blobs already present in the pull cache and on disk.
fn collect_unique_download_shas(
    blob_shas: &[String],
    pull_cache: &HashMap<String, String>,
    objects_dir: &Path,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut missing = Vec::new();
    for sha in blob_shas {
        if sha.is_empty() || !seen.insert(sha.clone()) {
            continue;
        }
        if let Some(dam_hash) = pull_cache.get(sha) {
            if objects_dir.join(dam_hash).exists() {
                continue;
            }
        }
        missing.push(sha.clone());
    }
    missing
}

fn human_size(n: usize) -> String {
    let f = n as f64;
    if f >= 1_048_576.0 {
        format!("{:.1} MB", f / 1_048_576.0)
    } else if f >= 1024.0 {
        format!("{:.0} KB", f / 1024.0)
    } else {
        format!("{} B", n)
    }
}

pub enum AuthMethod {
    FineGrainedToken {
        token: String,
    },
    ClassicToken {
        token: String,
    },
    SshKey {
        key_path: String,
        passphrase: Option<String>,
    },
}

pub struct GitHubSync {
    owner: String,
    repo: String,
    client: reqwest::blocking::Client,
}

impl GitHubSync {
    pub fn new() -> Self {
        let (owner, repo) = Self::get_target_repo();
        let auth = Self::resolve_auth();

        let token = match auth {
            AuthMethod::FineGrainedToken { token } | AuthMethod::ClassicToken { token } => token,
            AuthMethod::SshKey { .. } => {
                eprintln!("Error: SSH authentication is configured, but GitHub REST API operations require a personal access token.");
                String::new()
            }
        };

        let mut headers = reqwest::header::HeaderMap::new();
        if !token.is_empty() {
            if let Ok(value) = format!("Bearer {}", token).parse() {
                headers.insert(reqwest::header::AUTHORIZATION, value);
            }
        }
        headers.insert(
            reqwest::header::ACCEPT,
            "application/vnd.github.v3+json".parse().unwrap(),
        );
        headers.insert(
            reqwest::header::USER_AGENT,
            format!("DAM-CLI-Sync/{}", env!("CARGO_PKG_VERSION"))
                .parse()
                .unwrap(),
        );

        let client = reqwest::blocking::Client::builder()
            .default_headers(headers)
            .timeout(Duration::from_secs(120))
            .build()
            .unwrap();

        Self {
            owner,
            repo,
            client,
        }
    }

    fn extract_dam_seal_id(msg: &str) -> Option<String> {
        if let Some(start) = msg.find("[dam:") {
            if let Some(end) = msg[start + 5..].find(']') {
                return Some(msg[start + 5..start + 5 + end].trim().trim_matches('"').to_string());
            }
        }
        if let Some(start) = msg.find("DAM Sync [") {
            if let Some(end) = msg[start + 10..].find(']') {
                return Some(msg[start + 10..start + 10 + end].trim().trim_matches('"').to_string());
            }
        }
        None
    }

    fn extract_seal_id(msg: &str, fallback_sha: &str) -> String {
        Self::extract_dam_seal_id(msg)
            .unwrap_or_else(|| format!("seal_git_{}", &fallback_sha[..8]))
    }

    fn blob_cache_key(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }

    fn read_blob_cache_file() -> HashMap<String, HashMap<String, String>> {
        fs::read_to_string(BLOB_CACHE_PATH)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// dam-hash -> GitHub blob sha for blobs already uploaded to THIS repo (resume after failure).
    fn load_blob_cache(&self) -> HashMap<String, String> {
        Self::read_blob_cache_file()
            .remove(&self.blob_cache_key())
            .unwrap_or_default()
    }

    fn save_blob_cache(&self, cache: &HashMap<String, String>) {
        let mut all = Self::read_blob_cache_file();
        all.insert(self.blob_cache_key(), cache.clone());
        if let Ok(s) = serde_json::to_string(&all) {
            let _ = fs::write(BLOB_CACHE_PATH, s);
        }
    }

    fn clear_blob_cache(&self) {
        let mut all = Self::read_blob_cache_file();
        all.remove(&self.blob_cache_key());
        if let Ok(s) = serde_json::to_string(&all) {
            let _ = fs::write(BLOB_CACHE_PATH, s);
        }
    }

    fn read_pull_blob_cache_file() -> HashMap<String, HashMap<String, String>> {
        fs::read_to_string(PULL_BLOB_CACHE_PATH)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// GitHub blob sha -> dam-hash for blobs already downloaded from THIS repo.
    fn load_pull_blob_cache(&self) -> HashMap<String, String> {
        Self::read_pull_blob_cache_file()
            .remove(&self.blob_cache_key())
            .unwrap_or_default()
    }

    fn save_pull_blob_cache(&self, cache: &HashMap<String, String>) {
        let mut all = Self::read_pull_blob_cache_file();
        all.insert(self.blob_cache_key(), cache.clone());
        if let Ok(s) = serde_json::to_string(&all) {
            let _ = fs::write(PULL_BLOB_CACHE_PATH, s);
        }
    }

    /// GET with retry/backoff for transient network failures, 429, 5xx, and secondary rate limits.
    fn get_retry(
        &self,
        url: &str,
        timeout: Duration,
        label: &str,
    ) -> Result<reqwest::blocking::Response, Box<dyn Error>> {
        use reqwest::StatusCode as S;
        let mut delay_ms: u64 = 500;
        let mut last_err = String::new();

        for attempt in 1..=MAX_ATTEMPTS {
            let mut wait_ms = delay_ms;
            match self.client.get(url).timeout(timeout).send() {
                Ok(res) => {
                    let st = res.status();
                    if st.is_success() {
                        return Ok(res);
                    }
                    let retry_after = res
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<u64>().ok());
                    let remaining_zero = res
                        .headers()
                        .get("x-ratelimit-remaining")
                        .and_then(|v| v.to_str().ok())
                        .map(|v| v.trim() == "0")
                        .unwrap_or(false);
                    let detail = Self::format_api_response(res);
                    let lower = detail.to_lowercase();

                    let hard_rate_limit =
                        st == S::FORBIDDEN && remaining_zero && retry_after.is_none();
                    let retryable = !hard_rate_limit
                        && (st == S::TOO_MANY_REQUESTS
                            || st.is_server_error()
                            || (st == S::FORBIDDEN
                                && (retry_after.is_some() || lower.contains("rate limit"))));
                    if !retryable {
                        return Err(format!("{} failed:\n{}", label, detail).into());
                    }
                    if let Some(s) = retry_after {
                        wait_ms = s.max(1) * 1000;
                    }
                    last_err = detail;
                }
                Err(e) => {
                    last_err = e.to_string();
                }
            }

            if attempt < MAX_ATTEMPTS {
                thread::sleep(Duration::from_millis(wait_ms));
                delay_ms = (delay_ms * 2).min(10_000);
            }
        }
        Err(format!("{} failed after {} attempts:\n{}", label, MAX_ATTEMPTS, last_err).into())
    }

    /// Bootstraps an empty GitHub repository via the Contents API so the Git Data API
    /// (blobs, trees, commits, refs) becomes available, and polls until the commit is readable.
    fn bootstrap_empty_repo(&self) -> Result<(String, String), Box<dyn Error>> {
        println!(
            "💡 Empty repository detected. Bootstrapping initial commit to initialize GitHub Git DB..."
        );
        // Any previously cached blob SHAs cannot exist in a freshly initialized empty repo.
        self.clear_blob_cache();

        let init_url = format!(
            "https://api.github.com/repos/{}/{}/contents/.dam_keep",
            self.owner, self.repo
        );
        let init_body = serde_json::json!({
            "message": "Initialize DAM Reservoir",
            "content": general_purpose::STANDARD.encode("Initialized by DAM Cloud Sync.")
        });
        let init_res = self.client.put(&init_url).json(&init_body).send()?;
        if !init_res.status().is_success() {
            return Err(format!(
                "Failed to bootstrap empty repository:\n{}",
                Self::format_api_response(init_res)
            )
            .into());
        }

        let bootstrap_commit_sha = init_res
            .json::<serde_json::Value>()?
            .get("commit")
            .and_then(|commit| commit.get("sha"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .ok_or("GitHub created the bootstrap file but returned no commit SHA")?;

        let verify_url = format!(
            "https://api.github.com/repos/{}/{}/git/commits/{}",
            self.owner, self.repo, bootstrap_commit_sha
        );
        let mut delay_ms = 300u64;
        for attempt in 0..10 {
            if let Ok(resp) = self.client.get(&verify_url).send()
                && resp.status().is_success()
                && let Ok(commit) = resp.json::<serde_json::Value>()
                && let Some(tree_sha) = commit
                    .get("tree")
                    .and_then(|tree| tree.get("sha"))
                    .and_then(serde_json::Value::as_str)
            {
                return Ok((bootstrap_commit_sha, tree_sha.to_string()));
            }
            if attempt < 9 {
                thread::sleep(Duration::from_millis(delay_ms));
                delay_ms = (delay_ms * 2).min(1500);
            }
        }

        Err("GitHub accepted the bootstrap file but its commit/tree was not readable after polling".into())
    }

    /// Concurrently downloads any blobs not already present in `.dam/objects` and updates `pull_cache`.
    fn download_missing_blobs(
        &self,
        blob_shas: &[String],
        pull_cache: &mut HashMap<String, String>,
    ) -> Result<usize, Box<dyn Error>> {
        let objects_dir = Path::new(".dam/objects");
        fs::create_dir_all(objects_dir)?;
        let missing = collect_unique_download_shas(blob_shas, pull_cache, objects_dir);
        if missing.is_empty() {
            return Ok(0);
        }

        let total = missing.len();
        let next_idx = AtomicUsize::new(0);
        let abort = AtomicBool::new(false);
        let downloaded_map: Mutex<HashMap<String, String>> = Mutex::new(HashMap::new());
        let first_err: Mutex<Option<String>> = Mutex::new(None);
        let worker_count = BLOB_CONCURRENCY.min(total).max(1);

        thread::scope(|s| {
            for _ in 0..worker_count {
                s.spawn(|| {
                    loop {
                        if abort.load(Ordering::Relaxed) {
                            break;
                        }
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        if idx >= total {
                            break;
                        }
                        let blob_sha = &missing[idx];
                        let blob_url = format!(
                            "https://api.github.com/repos/{}/{}/git/blobs/{}",
                            self.owner, self.repo, blob_sha
                        );
                        let res = match self.get_retry(
                            &blob_url,
                            Duration::from_secs(90),
                            &format!("blob download {}", &blob_sha[..blob_sha.len().min(8)]),
                        ) {
                            Ok(r) => r,
                            Err(e) => {
                                let mut err_guard = first_err.lock().unwrap();
                                if err_guard.is_none() {
                                    *err_guard = Some(e.to_string());
                                }
                                abort.store(true, Ordering::Relaxed);
                                break;
                            }
                        };

                        let blob_json: serde_json::Value = match res.json() {
                            Ok(v) => v,
                            Err(e) => {
                                let mut err_guard = first_err.lock().unwrap();
                                if err_guard.is_none() {
                                    *err_guard = Some(format!("Failed to parse blob {}: {}", blob_sha, e));
                                }
                                abort.store(true, Ordering::Relaxed);
                                break;
                            }
                        };

                        let b64 = blob_json["content"].as_str().unwrap_or("").replace('\n', "");
                        let raw_data = match general_purpose::STANDARD.decode(&b64) {
                            Ok(d) => d,
                            Err(e) => {
                                let mut err_guard = first_err.lock().unwrap();
                                if err_guard.is_none() {
                                    *err_guard = Some(format!("Failed to decode blob {}: {}", blob_sha, e));
                                }
                                abort.store(true, Ordering::Relaxed);
                                break;
                            }
                        };

                        let mut hasher = Sha256::new();
                        hasher.update(&raw_data);
                        let dam_hash = format!("{:x}", hasher.finalize());

                        let dest_obj = objects_dir.join(&dam_hash);
                        if !dest_obj.exists() {
                            let tmp_obj = objects_dir.join(format!("{}.tmp.{}", dam_hash, idx));
                            let write_res: Result<(), String> = (|| {
                                let compressed_file =
                                    File::create(&tmp_obj).map_err(|e| e.to_string())?;
                                let mut encoder =
                                    ZlibEncoder::new(compressed_file, Compression::default());
                                encoder.write_all(&raw_data).map_err(|e| e.to_string())?;
                                encoder.finish().map_err(|e| e.to_string())?;
                                if let Err(e) = fs::rename(&tmp_obj, &dest_obj) {
                                    let _ = fs::remove_file(&tmp_obj);
                                    if !dest_obj.exists() {
                                        return Err(e.to_string());
                                    }
                                }
                                Ok(())
                            })();
                            if let Err(e) = write_res {
                                let mut err_guard = first_err.lock().unwrap();
                                if err_guard.is_none() {
                                    *err_guard = Some(format!("Failed to store object {}: {}", dam_hash, e));
                                }
                                abort.store(true, Ordering::Relaxed);
                                break;
                            }
                        }

                        downloaded_map
                            .lock()
                            .unwrap()
                            .insert(blob_sha.clone(), dam_hash);
                    }
                });
            }
        });

        let downloaded = downloaded_map.into_inner().unwrap();
        let count = downloaded.len();
        pull_cache.extend(downloaded);
        self.save_pull_blob_cache(pull_cache);

        if let Some(err) = first_err.into_inner().unwrap() {
            return Err(err.into());
        }

        Ok(count)
    }

    /// POST with retry/backoff. Retries timeouts, connection errors, 409, 429, 5xx and
    /// secondary rate limits (honouring Retry-After). A 404 is treated as permanent.
    fn post_retry(
        &self,
        url: &str,
        body: &serde_json::Value,
        timeout: Duration,
        label: &str,
    ) -> Result<reqwest::blocking::Response, Box<dyn Error>> {
        use reqwest::StatusCode as S;
        let mut delay_ms: u64 = 1000;
        let mut last_err = String::new();

        for attempt in 1..=MAX_ATTEMPTS {
            let mut wait_ms = delay_ms;
            match self.client.post(url).json(body).timeout(timeout).send() {
                Ok(res) => {
                    let st = res.status();
                    if st.is_success() {
                        return Ok(res);
                    }
                    let retry_after = res
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<u64>().ok());
                    let remaining_zero = res
                        .headers()
                        .get("x-ratelimit-remaining")
                        .and_then(|v| v.to_str().ok())
                        .map(|v| v.trim() == "0")
                        .unwrap_or(false);
                    let detail = Self::format_api_response(res);
                    let lower = detail.to_lowercase();

                    let hard_rate_limit = st == S::FORBIDDEN && remaining_zero && retry_after.is_none();
                    let retryable = is_retryable_post_status(
                        st,
                        hard_rate_limit,
                        retry_after,
                        &lower,
                    );
                    if !retryable {
                        return Err(format_post_failure(label, st, &detail).into());
                    }
                    if let Some(s) = retry_after {
                        wait_ms = s.max(1) * 1000;
                    }
                    last_err = detail;
                }
                Err(e) => {
                    // timeouts / connection resets
                    last_err = e.to_string();
                }
            }

            if attempt < MAX_ATTEMPTS {
                println!(
                    "    ↻ {} failed (attempt {}/{}), retrying in {:.1}s...",
                    label, attempt, MAX_ATTEMPTS, wait_ms as f32 / 1000.0
                );
                thread::sleep(Duration::from_millis(wait_ms));
                delay_ms = (delay_ms * 2).min(15_000);
            }
        }
        Err(format!("{} failed after {} attempts:\n{}", label, MAX_ATTEMPTS, last_err).into())
    }

    /// Builds the remote tree in chunks: each request uses the previous request's tree as its
    /// base_tree, so GitHub never has to process thousands of entries in one call (which makes
    /// it answer 422 "request timed out ... input was too large"). Shrinks chunks on timeout.
    fn build_tree_incrementally(
        &self,
        items: &[serde_json::Value],
        base: Option<&str>,
    ) -> Result<String, Box<dyn Error>> {
        let tree_url = format!(
            "https://api.github.com/repos/{}/{}/git/trees",
            self.owner, self.repo
        );
        let total = items.len();
        let mut base_sha: Option<String> = base.map(String::from);
        let mut chunk_size = TREE_CHUNK_START;
        let mut pos = 0usize;
        println!("🌲 Building remote tree ({} entries)...", total);

        while pos < total {
            let end = (pos + chunk_size).min(total);
            let mut body = serde_json::json!({ "tree": items[pos..end].to_vec() });
            if let Some(ref b) = base_sha {
                body["base_tree"] = serde_json::json!(b);
            }

            match self.post_retry(&tree_url, &body, Duration::from_secs(180), "tree creation") {
                Ok(res) => {
                    let sha = res
                        .json::<serde_json::Value>()?["sha"]
                        .as_str()
                        .ok_or("GitHub returned no sha for the new tree")?
                        .to_string();
                    base_sha = Some(sha);
                    pos = end;
                    println!("  ✓ tree entries {}/{}", pos, total);
                }
                Err(e) => {
                    let msg = e.to_string();
                    let too_big = msg.contains("HTTP 422")
                        && (msg.contains("timed out") || msg.contains("too large"));
                    if too_big && chunk_size > TREE_CHUNK_MIN {
                        chunk_size = (chunk_size / 2).max(TREE_CHUNK_MIN);
                        println!(
                            "  ↳ GitHub timed out on that chunk; retrying with {} entries per request...",
                            chunk_size
                        );
                        continue;
                    }
                    if msg.contains("HTTP 422") && !too_big {
                        // Other 422s usually mean a cached blob no longer exists remotely.
                        self.clear_blob_cache();
                        println!("  ⚠️ Cleared the upload-resume cache; re-run the push to re-upload blobs.");
                    }
                    // GitHub answers 404 (not 403) when the token may not write workflow files.
                    // The wording avoids is_tree_not_found_error, so blobs are not re-uploaded.
                    if msg.contains("HTTP 404")
                        && !msg.contains("Check the repository name")
                        && items[pos..end].iter().any(|item| {
                            item["path"]
                                .as_str()
                                .is_some_and(|path| path.starts_with(".github/workflows/"))
                        })
                    {
                        return Err(format!(
                            "GitHub returned 404 for a tree containing .github/workflows/ files.\n\
                             Most likely the token lacks workflow permission: add the 'workflow' \
                             scope (classic token) or 'Workflows: Read and write' (fine-grained).\n\
                             Also check that the token has contents write access to {}/{}.",
                            self.owner, self.repo
                        )
                        .into());
                    }
                    return Err(e);
                }
            }
        }
        base_sha.ok_or_else(|| "Tree build produced no result".into())
    }

    fn format_api_response(resp: reqwest::blocking::Response) -> String {
        let status = resp.status();
        let path = resp.url().path().to_string();
        let header = |name: &str| {
            resp.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let scopes = header("x-oauth-scopes");
        let needed = header("x-accepted-github-permissions");
        let sso = header("x-github-sso");
        let rate_remaining = header("x-ratelimit-remaining");
        let body = resp
            .text()
            .unwrap_or_else(|_| "<unable to read response body>".to_string());

        let hint = diagnose_failure(&FailureInfo {
            status: status.as_u16(),
            path: &path,
            body: &body,
            scopes: scopes.as_deref(),
            needed: needed.as_deref(),
            sso: sso.as_deref(),
            rate_remaining: rate_remaining.as_deref(),
        });
        let mut preview: String = body
            .lines()
            .take(10)
            .collect::<Vec<_>>()
            .join("\n")
            .chars()
            .take(1000)
            .collect();
        if preview.len() < body.trim_end().len() {
            preview.push_str("...");
        }
        match hint {
            Some(hint) => format!("HTTP {}\n{}\n{}", status, preview, hint),
            None => format!("HTTP {}\n{}", status, preview),
        }
    }

    fn parse_cred(cred: Credential) -> AuthMethod {
        match cred.cred_type.as_str() {
            "SshKey" => AuthMethod::SshKey {
                key_path: cred.secret,
                passphrase: cred.extra,
            },
            "ClassicToken" => AuthMethod::ClassicToken { token: cred.secret },
            _ => AuthMethod::FineGrainedToken { token: cred.secret },
        }
    }

    fn resolve_auth() -> AuthMethod {
        let config_path = ".dam/config.toml";
        let content = fs::read_to_string(config_path).unwrap_or_default();

        if let Some(alias) = get_toml_val(&content, "github_cred_alias") {
            if let Ok(cred) =
                get_credential(&alias, false).or_else(|_| get_credential(&alias, true))
            {
                return Self::parse_cred(cred);
            }
        }

        if !crate::prompts::can_prompt() {
            eprintln!("GitHub credentials are not configured. Set github_cred_alias to an existing credential alias; headless mode will not prompt or create credentials.");
            return AuthMethod::FineGrainedToken {
                token: String::new(),
            };
        }

        println!("\n🔑 Authentication Required for GitHub Provider");
        let aliases = load_aliases();

        if !aliases.is_empty() {
            println!("Existing Credentials (Keychain/Vault):");
            for (i, alias) in aliases.iter().enumerate() {
                println!("  {}. {}", i + 1, alias);
            }
            println!("  {}. Create a NEW credential", aliases.len() + 1);
            print!("Choose [1-{}]: ", aliases.len() + 1);
            io::stdout().flush().unwrap();

            let mut choice = String::new();
            let _ = crate::prompts::read_line(&mut choice);
            let choice_idx = choice.trim().parse::<usize>().unwrap_or(0);

            if choice_idx > 0 && choice_idx <= aliases.len() {
                let chosen_alias = &aliases[choice_idx - 1];
                let cred = match get_credential(chosen_alias, false)
                    .or_else(|_| get_credential(chosen_alias, true))
                {
                    Ok(credential) => credential,
                    Err(error) => {
                        eprintln!("Failed to load credential '{}': {}", chosen_alias, error);
                        return AuthMethod::FineGrainedToken { token: String::new() };
                    }
                };

                let updated_content =
                    set_toml_val(&content, "github_cred_alias", chosen_alias, true);
                let _ = fs::write(config_path, updated_content);
                return Self::parse_cred(cred);
            }
        }

        println!("Creating new credential...");
        print!("Enter new alias name (e.g., github_token_main): ");
        io::stdout().flush().unwrap();
        let mut alias = String::new();
        let _ = crate::prompts::read_line(&mut alias);
        let alias = alias.trim().to_string();

        println!("Select Type:");
        println!("  1. Fine-Grained Token (Recommended)");
        println!("  2. Classic Token");
        println!("  3. SSH Key");
        print!("Choice [1-3]: ");
        io::stdout().flush().unwrap();
        let mut choice = String::new();
        let _ = crate::prompts::read_line(&mut choice);

        let (cred_type, secret) = match choice.trim() {
            "3" => {
                print!("Enter path to private SSH key: ");
                io::stdout().flush().unwrap();
                let mut path = String::new();
                let _ = crate::prompts::read_line(&mut path);
                ("SshKey", path.trim().to_string())
            }
            _ => {
                let token = crate::prompts::read_secret("Enter GitHub Token: ")
                    .unwrap_or_default();
                let ctype = if choice.trim() == "1" {
                    "FineGrainedToken"
                } else {
                    "ClassicToken"
                };
                (ctype, token.trim().to_string())
            }
        };

        let cred = Credential {
            alias: alias.clone(),
            cred_type: cred_type.to_string(),
            secret,
            extra: None,
        };

        if alias.is_empty() || cred.secret.is_empty() {
            eprintln!("Credential setup cancelled: both the alias and secret must be provided.");
            return AuthMethod::FineGrainedToken { token: String::new() };
        }

        if let Err(e) = save_credential(cred.clone(), false) {
            println!(
                "⚠️ OS Keychain failed ({}). Falling back to encrypted Vault...",
                e
            );
            match save_credential(cred.clone(), true) {
                Ok(()) => println!("✓ Credential saved to Encrypted Vault."),
                Err(error) => println!("❌ Could not save credential to the encrypted vault: {error}"),
            }
        } else {
            println!("✓ Credential saved to OS Keychain.");
        }

        let updated_content = set_toml_val(&content, "github_cred_alias", &alias, true);
        let _ = fs::write(config_path, updated_content);

        Self::parse_cred(cred)
    }

    fn get_target_repo() -> (String, String) {
        let config_path = ".dam/config.toml";
        let content = fs::read_to_string(config_path).unwrap_or_default();

        if let Some(repo_val) = get_toml_val(&content, "github_repo") {
            let parts: Vec<&str> = repo_val.split('/').collect();
            if parts.len() == 2 && !parts[0].is_empty() && !parts[1].is_empty() {
                return (parts[0].to_string(), parts[1].to_string());
            }
        }

        print!("Enter target GitHub repository (format: owner/repo_name): ");
        io::stdout().flush().unwrap();
        let mut input = String::new();
        let _ = crate::prompts::read_line(&mut input);
        let repo_str = input.trim();
        let parts: Vec<&str> = repo_str.split('/').collect();

        if parts.len() == 2 && !parts[0].is_empty() && !parts[1].is_empty() {
            let updated_content = set_toml_val(&content, "github_repo", repo_str, true);
            let _ = fs::write(config_path, updated_content);
            println!("✓ Target repository configuration saved.");
            return (parts[0].to_string(), parts[1].to_string());
        }

        eprintln!("Error: GitHub repository is not configured. Set github_repo to owner/repo in .dam/config.toml before using GitHub sync.");
        (String::new(), String::new())
    }
}

impl SyncProvider for GitHubSync {
    fn check_diff(&self, stream: &str) -> Result<(usize, usize), Box<dyn Error>> {
        let meta = crate::commands::stream::get_or_create_meta(stream);
        let local_seals = count_local_seal_chain(meta.latest_seal);

        let commits_url = format!(
            "https://api.github.com/repos/{}/{}/commits?sha={}&per_page=100",
            self.owner, self.repo, stream
        );
        let commits_resp = self.client.get(&commits_url).send()?;

        if is_empty_repo_status(commits_resp.status()) {
            // Empty GitHub repository (no initial commit yet): all local seals are ahead, 0 behind.
            return Ok((local_seals.len(), 0));
        }

        if commits_resp.status() == reqwest::StatusCode::NOT_FOUND {
            // Distinguish a non-existent repository from a stream/branch not yet pushed.
            let repo_url = format!("https://api.github.com/repos/{}/{}", self.owner, self.repo);
            if let Ok(repo_resp) = self.client.get(&repo_url).send() {
                if repo_resp.status().is_success() {
                    return Ok((local_seals.len(), 0));
                }
            }
        }

        if !commits_resp.status().is_success() {
            return Err(format!(
                "GitHub API error while checking commits for '{}':\n{}",
                stream,
                Self::format_api_response(commits_resp)
            )
            .into());
        }

        let commits: Vec<serde_json::Value> = commits_resp.json()?;
        let mut remote_seal_ids = Vec::new();

        // Build a remote seal id list using deterministic mapping for non-DAM commits.
        for c in &commits {
            if is_dam_bootstrap_commit(c) {
                continue;
            }
            if let Some(seal_id) = remote_seal_id(c) {
                remote_seal_ids.push(seal_id);
            }
        }

        // Optional debug dump when troubleshooting mismatched ahead/behind counts
        if std::env::var_os("DAM_DEBUG_SYNC").is_some() {
            println!("--- DAM DEBUG: Remote seal ids (latest first, showing up to 50) ---");
            for (i, id) in remote_seal_ids.iter().take(50).enumerate() {
                println!("  {}: {}", i + 1, id);
            }
            println!("--- DAM DEBUG: Local seals (latest first) ---");
            for (i, id) in local_seals.iter().take(50).enumerate() {
                println!("  {}: {}", i + 1, id);
            }
            println!("--- END DEBUG ---");
        }

        let mut ahead = 0;
        for ls in &local_seals {
            if !remote_seal_ids.contains(ls) {
                ahead += 1;
            } else {
                break;
            }
        }

        let mut behind = 0;
        for sid in &remote_seal_ids {
            if sid.is_empty() {
                continue;
            }
            if local_seals.contains(sid) {
                break;
            }
            behind += 1;
        }

        Ok((ahead, behind))
    }

    fn show_diff(&self, stream: &str) -> Result<(), Box<dyn Error>> {
        let meta = crate::commands::stream::get_or_create_meta(stream);
        let local_files: HashMap<String, String> = if let Some(seal_id) = meta.latest_seal {
            let seal_path = format!(".dam/seals/{seal_id}.json");
            let content = fs::read_to_string(&seal_path)?;
            let seal: Seal = serde_json::from_str(&content)?;
            seal.files
                .into_iter()
                .filter(|entry| !entry.is_dir && !is_dam_internal_path(&entry.path))
                .map(|entry| (normalize_git_path(&entry.path), entry.hash))
                .collect()
        } else {
            HashMap::new()
        };

        let commits_url = format!(
            "https://api.github.com/repos/{}/{}/commits?sha={}&per_page=1",
            self.owner, self.repo, stream
        );
        let commits_resp = self.client.get(&commits_url).send()?;
        if is_empty_repo_status(commits_resp.status()) {
            println!("File diff for '{stream}': remote branch is empty.");
            for path in local_files.keys() {
                println!("  + {path}");
            }
            return Ok(());
        }
        if !commits_resp.status().is_success() {
            return Err(format!(
                "Could not load remote branch '{stream}':\n{}",
                Self::format_api_response(commits_resp)
            )
            .into());
        }
        let commits: Vec<serde_json::Value> = commits_resp.json()?;
        let Some((_, tree_sha)) = extract_commit_head_shas(&commits) else {
            println!("File diff for '{stream}': no remote tree is available.");
            return Ok(());
        };
        let tree_url = format!(
            "https://api.github.com/repos/{}/{}/git/trees/{}?recursive=1",
            self.owner, self.repo, tree_sha
        );
        let response = self.get_retry(&tree_url, Duration::from_secs(90), "remote diff tree")?;
        let tree: serde_json::Value = response.json()?;
        let mut remote_files = HashMap::new();
        if let Some(entries) = tree["tree"].as_array() {
            for entry in entries {
                if entry["type"] != "blob" {
                    continue;
                }
                let Some(path) = entry["path"].as_str() else {
                    continue;
                };
                if is_dam_internal_path(path) {
                    continue;
                }
                if let Some(sha) = entry["sha"].as_str() {
                    remote_files.insert(normalize_git_path(path), sha.to_string());
                }
            }
        }

        let blob_cache = self.load_blob_cache();
        let changes = classify_file_diff(&local_files, &remote_files, &blob_cache);
        println!("File diff for '{stream}' (+ local, - remote-only, ~ changed/uncached):");
        if changes.is_empty() {
            println!("  No file-level differences detected.");
        } else {
            for (kind, path) in changes {
                println!("  {kind} {path}");
            }
        }
        Ok(())
    }

    fn push(&self, stream: &str, force: bool) -> Result<(), Box<dyn Error>> {
        let meta = crate::commands::stream::get_or_create_meta(stream);
        let latest_seal_id = meta
            .latest_seal
            .clone()
            .ok_or(format!("No seals available in stream '{}'.", stream))?;

        let seal_path = format!(".dam/seals/{}.json", latest_seal_id);
        let content = fs::read_to_string(&seal_path)?;
        let latest_seal: Seal = serde_json::from_str(&content)?;

        let commits_url = format!(
            "https://api.github.com/repos/{}/{}/commits?sha={}&per_page=100",
            self.owner, self.repo, stream
        );
        let commits_resp = self.client.get(&commits_url).send()?;
        // Only classic and OAuth tokens report scopes; None means unknown.
        let token_scopes = commits_resp
            .headers()
            .get("x-oauth-scopes")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);

        let mut base_git_sha = None;
        let mut base_seal_id = None;
        let mut parent_shas = Vec::new();
        let mut repo_is_empty = false;

        if is_empty_repo_status(commits_resp.status()) {
            repo_is_empty = true;
        } else if commits_resp.status().is_success() {
            let commits: Vec<serde_json::Value> = commits_resp.json()?;
            if let Some((commit_sha, tree_sha)) = extract_commit_head_shas(&commits) {
                parent_shas.push(commit_sha);
                // Always extend the actual remote head tree, even when its commit is not
                // represented by a local DAM seal (for example the .dam_keep bootstrap).
                base_git_sha = Some(tree_sha);
            }
            for c in &commits {
                let msg = c["commit"]["message"].as_str().unwrap_or("");
                let sha = c["sha"].as_str().unwrap_or("");
                let sid = Self::extract_seal_id(msg, sha);
                if Path::new(&format!(".dam/seals/{}.json", sid)).exists() {
                    base_seal_id = Some(sid);
                    break;
                }
            }
        } else if commits_resp.status() == reqwest::StatusCode::NOT_FOUND {
            let repo_url = format!("https://api.github.com/repos/{}/{}", self.owner, self.repo);
            let repo_resp = self.client.get(repo_url).send()?;
            if !repo_resp.status().is_success() {
                return Err(format!(
                    "GitHub repository {}/{} is not readable. Check github_repo and token access.\n{}",
                    self.owner,
                    self.repo,
                    Self::format_api_response(repo_resp)
                )
                .into());
            }
        } else {
            return Err(format!(
                "GitHub returned an error while reading remote stream '{}':\n{}",
                stream,
                Self::format_api_response(commits_resp)
            )
            .into());
        }

        if repo_is_empty {
            let (commit_sha, tree_sha) = self.bootstrap_empty_repo()?;
            parent_shas.push(commit_sha);
            base_git_sha = Some(tree_sha);
        } else if parent_shas.is_empty() {
            let base_stream = meta.target.as_deref().unwrap_or("main");
            println!(
                "  ↳ Brand new remote stream detected. Stitching history to base stream '{}'...",
                base_stream
            );
            let base_ref_url = format!(
                "https://api.github.com/repos/{}/{}/git/refs/heads/{}",
                self.owner, self.repo, base_stream
            );
            let base_res = self.client.get(&base_ref_url).send()?;
            if base_res.status().is_success() {
                if let Some(sha_str) = base_res
                    .json::<serde_json::Value>()
                    .ok()
                    .and_then(|v| v["object"]["sha"].as_str().map(String::from))
                {
                    parent_shas.push(sha_str.clone());
                    let commit_url = format!(
                        "https://api.github.com/repos/{}/{}/git/commits/{}",
                        self.owner, self.repo, sha_str
                    );
                    let commit_res = self.client.get(&commit_url).send()?;
                    if commit_res.status().is_success() {
                        if let Some(tree_sha) = commit_res
                            .json::<serde_json::Value>()
                            .ok()
                            .and_then(|v| v["tree"]["sha"].as_str().map(String::from))
                        {
                            base_git_sha = Some(tree_sha);
                        }
                    }
                }
            }

            if parent_shas.is_empty() {
                let commits_res = self
                    .client
                    .get(format!(
                        "https://api.github.com/repos/{}/{}/commits?per_page=1",
                        self.owner, self.repo
                    ))
                    .send()?;
                if is_empty_repo_status(commits_res.status()) {
                    let (commit_sha, tree_sha) = self.bootstrap_empty_repo()?;
                    parent_shas.push(commit_sha);
                    base_git_sha = Some(tree_sha);
                } else if commits_res.status() == reqwest::StatusCode::NOT_FOUND {
                    return Err("GitHub repository has no readable default branch. The configured repository may be empty or inaccessible; ensure its initial commit is visible and the token has repository contents access.".into());
                } else if commits_res.status().is_success() {
                    let commits = commits_res.json::<Vec<serde_json::Value>>()?;
                    if let Some((commit_sha, tree_sha)) = extract_commit_head_shas(&commits) {
                        parent_shas.push(commit_sha);
                        base_git_sha = Some(tree_sha);
                    }
                } else {
                    return Err(format!(
                        "GitHub returned an error while locating the default branch:\n{}",
                        Self::format_api_response(commits_res)
                    )
                    .into());
                }
            }

            if !parent_shas.is_empty() && base_git_sha.is_none() {
                return Err("Found a remote parent commit but could not read its tree SHA; refusing to create a detached remote tree. Check repository permissions and retry.".into());
            }
        }

        println!(
            "🚀 Pushing Stream '{}' natively to GitHub Git database...",
            stream
        );

        let mut base_seal_files = Vec::new();
        if let Some(ref bid) = base_seal_id {
            if let Ok(c) = fs::read_to_string(format!(".dam/seals/{}.json", bid)) {
                if let Ok(s) = serde_json::from_str::<Seal>(&c) {
                    base_seal_files = s.files;
                }
            }
        }
        // Fetch actual remote paths from GitHub to guarantee deleted files are wiped even during Force Push
        let mut remote_paths = HashSet::new();
        if let Some(ref bg_sha) = base_git_sha {
            let tree_url = format!(
                "https://api.github.com/repos/{}/{}/git/trees/{}?recursive=1",
                self.owner, self.repo, bg_sha
            );
            if let Ok(res) = self.client.get(&tree_url).send() {
                if let Ok(tree_json) = res.json::<serde_json::Value>() {
                    if let Some(tree_arr) = tree_json["tree"].as_array() {
                        for item in tree_arr {
                            if item["type"] == "blob" {
                                if let Some(p) = item["path"].as_str() {
                                    remote_paths.insert(p.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }

        let base_file_map: HashMap<String, &str> = base_seal_files
            .iter()
            .map(|bf| (normalize_git_path(&bf.path), bf.hash.as_str()))
            .collect();

        let mut changed_files = Vec::new();
        let mut active_paths = HashSet::new();

        for hf in &latest_seal.files {
            if hf.is_dir {
                continue;
            }
            let norm_path = normalize_git_path(&hf.path);
            if norm_path.is_empty() || norm_path.starts_with(".dam/") {
                continue;
            }
            active_paths.insert(norm_path.clone());
            let changed = match base_file_map.get(&norm_path) {
                Some(&base_hash) => base_hash != hf.hash,
                None => true,
            };
            if changed {
                let mut entry = hf.clone();
                entry.path = norm_path;
                changed_files.push(entry);
            }
        }

        let total = changed_files.len();

        let lacks_workflow = token_scopes
            .as_deref()
            .is_some_and(|scopes| !has_scope(scopes, "workflow"));
        if lacks_workflow
            && changed_files
                .iter()
                .any(|f| f.path.starts_with(".github/workflows/"))
        {
            eprintln!(
                "⚠️ This push includes workflow files, but your token has no 'workflow' scope. GitHub may reject it."
            );
        }
        let mut blob_cache = self.load_blob_cache();
        let blob_url = format!(
            "https://api.github.com/repos/{}/{}/git/blobs",
            self.owner, self.repo
        );
        let mut tree_items = Vec::new();
        let mut skipped: Vec<String> = Vec::new();
        let mut reused = 0usize;
        let started = Instant::now();
        println!("📦 {} file(s) to sync.", total);

        let unique_uploads = collect_unique_upload_hashes(&changed_files, &blob_cache);
        let mut upload_jobs: Vec<(String, String)> = Vec::new();
        let mut invalid_hashes: HashSet<String> = HashSet::new();

        for (hash, sample_path) in unique_uploads {
            let obj_path = Path::new(".dam/objects").join(&hash);
            if !obj_path.exists() {
                println!("  ⚠️ Object {} missing for {}. Skipping.", hash, sample_path);
                invalid_hashes.insert(hash);
                continue;
            }
            upload_jobs.push((hash, sample_path));
        }

        let upload_total = upload_jobs.len();
        let uploaded_count = AtomicUsize::new(0);
        let bytes_sent_atomic = AtomicUsize::new(0);
        let skipped_hashes_mutex: Mutex<HashSet<String>> = Mutex::new(invalid_hashes);

        if upload_total > 0 {
            let next_idx = AtomicUsize::new(0);
            let abort = AtomicBool::new(false);
            let new_blobs: Mutex<HashMap<String, String>> = Mutex::new(HashMap::new());
            let first_err: Mutex<Option<String>> = Mutex::new(None);
            let worker_count = BLOB_CONCURRENCY.min(upload_total).max(1);

            println!(
                "⬆️  Uploading {} unique blob(s) with {} parallel worker(s)...",
                upload_total, worker_count
            );

            thread::scope(|s| {
                for _ in 0..worker_count {
                    s.spawn(|| {
                        loop {
                            if abort.load(Ordering::Relaxed) {
                                break;
                            }
                            let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                            if idx >= upload_total {
                                break;
                            }
                            let (ref hash, ref sample_path) = upload_jobs[idx];
                            let obj_path = Path::new(".dam/objects").join(hash);

                            let raw_data = match (|| -> Result<Vec<u8>, String> {
                                let compressed_file =
                                    File::open(&obj_path).map_err(|e| e.to_string())?;
                                let mut decoder = ZlibDecoder::new(compressed_file);
                                let mut buf = Vec::new();
                                decoder.read_to_end(&mut buf).map_err(|e| e.to_string())?;
                                Ok(buf)
                            })() {
                                Ok(d) => d,
                                Err(e) => {
                                    let mut guard = first_err.lock().unwrap();
                                    if guard.is_none() {
                                        *guard = Some(format!("Failed reading {}: {}", sample_path, e));
                                    }
                                    abort.store(true, Ordering::Relaxed);
                                    break;
                                }
                            };

                            let raw_len = raw_data.len();
                            if raw_len > MAX_BLOB_BYTES {
                                println!(
                                    "  ⛔ {} is {} - over GitHub's 100 MB limit. NOT uploaded.",
                                    sample_path,
                                    human_size(raw_len)
                                );
                                skipped_hashes_mutex.lock().unwrap().insert(hash.clone());
                                continue;
                            }
                            if raw_len > WARN_BLOB_BYTES {
                                println!(
                                    "  ⚠️ {} is large ({}); this may take a while.",
                                    sample_path,
                                    human_size(raw_len)
                                );
                            }

                            let b64_content = general_purpose::STANDARD.encode(&raw_data);
                            drop(raw_data);
                            let blob_body =
                                serde_json::json!({ "content": b64_content, "encoding": "base64" });
                            drop(b64_content);

                            // Allow more time for bigger files: 60s base + 15s per MB, capped at 15 min.
                            let timeout =
                                Duration::from_secs((60 + (raw_len as u64 / 1_048_576) * 15).min(900));
                            let res = match self.post_retry(
                                &blob_url,
                                &blob_body,
                                timeout,
                                &format!("blob upload for {}", sample_path),
                            ) {
                                Ok(r) => r,
                                Err(e) => {
                                    let mut guard = first_err.lock().unwrap();
                                    if guard.is_none() {
                                        *guard = Some(e.to_string());
                                    }
                                    abort.store(true, Ordering::Relaxed);
                                    break;
                                }
                            };

                            let sha = match res
                                .json::<serde_json::Value>()
                                .map_err(|e| e.to_string())
                                .and_then(|v| {
                                    v["sha"]
                                        .as_str()
                                        .map(String::from)
                                        .ok_or_else(|| "GitHub returned no sha for the uploaded blob".to_string())
                                }) {
                                Ok(s) => s,
                                Err(e) => {
                                    let mut guard = first_err.lock().unwrap();
                                    if guard.is_none() {
                                        *guard = Some(e);
                                    }
                                    abort.store(true, Ordering::Relaxed);
                                    break;
                                }
                            };

                            let done = uploaded_count.fetch_add(1, Ordering::Relaxed) + 1;
                            bytes_sent_atomic.fetch_add(raw_len, Ordering::Relaxed);
                            println!(
                                "  [{}/{}] ⬆ {} ({})",
                                done,
                                upload_total,
                                sample_path,
                                human_size(raw_len)
                            );
                            new_blobs.lock().unwrap().insert(hash.clone(), sha);
                        }
                    });
                }
            });

            blob_cache.extend(new_blobs.into_inner().unwrap());
            self.save_blob_cache(&blob_cache);

            if let Some(err) = first_err.into_inner().unwrap() {
                return Err(err.into());
            }
        }

        let skipped_hashes = skipped_hashes_mutex.into_inner().unwrap();
        let uploaded_hashes: HashSet<&str> = upload_jobs.iter().map(|(h, _)| h.as_str()).collect();
        let uploaded = uploaded_count.load(Ordering::Relaxed);
        let bytes_sent = bytes_sent_atomic.load(Ordering::Relaxed);

        for file_entry in &changed_files {
            if skipped_hashes.contains(&file_entry.hash) {
                skipped.push(file_entry.path.clone());
                continue;
            }
            if let Some(sha) = blob_cache.get(&file_entry.hash) {
                if !uploaded_hashes.contains(file_entry.hash.as_str()) {
                    reused += 1;
                }
                tree_items.push(serde_json::json!({
                    "path": file_entry.path,
                    "mode": "100644",
                    "type": "blob",
                    "sha": sha
                }));
            } else {
                skipped.push(file_entry.path.clone());
            }
        }

        println!(
            "✓ Blobs done: {} uploaded ({}), {} reused, {} skipped in {:.1}s.",
            uploaded,
            human_size(bytes_sent),
            reused,
            skipped.len(),
            started.elapsed().as_secs_f32()
        );
        if !skipped.is_empty() {
            println!("⚠️ These files were NOT included in the push:");
            for p in &skipped {
                println!("    - {}", p);
            }
        }
        // Explicitly delete files from remote tree only when extending an existing base_tree
        if base_git_sha.is_some() {
            for remote_p in remote_paths {
                let norm_remote = normalize_git_path(&remote_p);
                if should_delete_remote_path(&norm_remote, &active_paths) {
                    tree_items.push(serde_json::json!({ "path": norm_remote, "mode": "100644", "type": "blob", "sha": serde_json::Value::Null }));
                }
            }
        }

        let tree_sha = if tree_items.is_empty() {
            base_git_sha
                .clone()
                .ok_or("No file changes detected and no base tree available.")?
        } else {
            self.build_tree_incrementally(&tree_items, base_git_sha.as_deref())?
        };

        let commit_url = format!(
            "https://api.github.com/repos/{}/{}/git/commits",
            self.owner, self.repo
        );
        // Clean commit titles: store tracking metadata in the description footer!
        let commit_message = if latest_seal.message.contains("[dam:") {
            latest_seal.message.clone()
        } else {
            format!("{}\n\n[dam:{}]", latest_seal.message, latest_seal.id)
        };

        let mut commit_body = serde_json::json!({ "message": commit_message, "tree": tree_sha });
        if !parent_shas.is_empty() {
            commit_body["parents"] = serde_json::json!(parent_shas);
        }

        let res = self.post_retry(
            &commit_url,
            &commit_body,
            Duration::from_secs(120),
            "commit creation",
        )?;
        let new_commit_sha = res.json::<serde_json::Value>()?["sha"]
            .as_str()
            .ok_or("GitHub returned no sha for the new commit")?
            .to_string();

        let ref_url = format!(
            "https://api.github.com/repos/{}/{}/git/refs/heads/{}",
            self.owner, self.repo, stream
        );
        let update_ref_body = serde_json::json!({ "sha": new_commit_sha, "force": force });
        let patch_res = self.client.patch(&ref_url).json(&update_ref_body).send()?;

        if !patch_res.status().is_success() {
            let status = patch_res.status().as_u16();
            let detail = Self::format_api_response(patch_res);
            // Only a missing ref should fall through to creating one.
            if !(status == 404 || detail.contains("Reference does not exist")) {
                return Err(format!("updating refs/heads/{} failed:\n{}", stream, detail).into());
            }
            let create_ref_url = format!(
                "https://api.github.com/repos/{}/{}/git/refs",
                self.owner, self.repo
            );
            let create_ref_body = serde_json::json!({ "ref": format!("refs/heads/{}", stream), "sha": new_commit_sha });
            self.post_retry(
                &create_ref_url,
                &create_ref_body,
                Duration::from_secs(60),
                &format!("creating stream reference refs/heads/{}", stream),
            )?;
        }

        // Keep blob_cache persisted for subsequent pushes (auto-cleared on 422 or empty-repo bootstrap).

        println!(
            "✓ Successfully pushed stream '{}' to remote repository natively!",
            stream
        );
        Ok(())
    }

    fn sync_release(
        &self,
        release_name: &str,
        release_version: &str,
        seal_id: &str,
        stream: &str,
        description: Option<&String>,
        tags: &[String],
    ) -> Result<String, Box<dyn Error>> {
        let body_description = if let Some(desc) = description {
            if tags.is_empty() {
                format!("{}\n\nDAM release from seal {}", desc.trim(), seal_id)
            } else {
                format!("{}\n\nTags: {}\n\nDAM release from seal {}", desc.trim(), tags.join(", "), seal_id)
            }
        } else if tags.is_empty() {
            format!("DAM release from seal {}", seal_id)
        } else {
            format!("Tags: {}\n\nDAM release from seal {}", tags.join(", "), seal_id)
        };

        let safe_tag = release_version
            .replace('/', "_")
            .replace(' ', "_")
            .replace('\n', "_");
        let tag_url = format!(
            "https://api.github.com/repos/{}/{}/releases/tags/{}",
            self.owner,
            self.repo,
            safe_tag
        );

        let mut release_id = None;
        if let Ok(resp) = self.client.get(&tag_url).send() {
            if resp.status().is_success() {
                if let Ok(existing) = resp.json::<serde_json::Value>() {
                    if let Some(id) = existing["id"].as_u64() {
                        release_id = Some(id);
                    }
                }
            }
        }

        let release_body = serde_json::json!({
            "tag_name": safe_tag,
            "name": release_name,
            "body": body_description,
            "draft": false,
            "prerelease": false,
            "target_commitish": stream,
        });

        let result = if let Some(id) = release_id {
            let update_url = format!(
                "https://api.github.com/repos/{}/{}/releases/{}",
                self.owner, self.repo, id
            );
            let resp = self.client.patch(&update_url).json(&release_body).send()?;
            if !resp.status().is_success() {
                return Err(format!(
                    "Failed to update GitHub release '{}': {}",
                    release_name,
                    Self::format_api_response(resp)
                )
                .into());
            }
            Ok(format!("Updated GitHub release '{}'", release_name))
        } else {
            let create_url = format!(
                "https://api.github.com/repos/{}/{}/releases",
                self.owner, self.repo
            );
            let resp = self.client.post(&create_url).json(&release_body).send()?;
            if !resp.status().is_success() {
                return Err(format!(
                    "Failed to create GitHub release '{}': {}",
                    release_name,
                    Self::format_api_response(resp)
                )
                .into());
            }
            Ok(format!("Created GitHub release '{}'", release_name))
        };

        result
    }

    fn pull(&self, stream: &str, force: bool) -> Result<(), Box<dyn Error>> {
        println!("📡 Checking remote Git commits for stream '{}'...", stream);

        let commits_url = format!(
            "https://api.github.com/repos/{}/{}/commits?sha={}&per_page=100",
            self.owner, self.repo, stream
        );
        let commits_resp = self.client.get(&commits_url).send()?;

        if is_empty_repo_status(commits_resp.status()) {
            println!("ℹ️  Remote repository is empty (no commits yet). Nothing to pull.");
            return Ok(());
        }

        if !commits_resp.status().is_success() {
            return Err(format!(
                "Could not find remote stream '{}'.\n{}",
                stream,
                Self::format_api_response(commits_resp)
            )
            .into());
        }

        let commits: Vec<serde_json::Value> = commits_resp.json()?;
        let mut local_meta = crate::commands::stream::get_or_create_meta(stream);
        let original_local_seal_id = local_meta.latest_seal.clone();
        // 1. Gather our local history chain
        let local_seals = count_local_seal_chain(original_local_seal_id.clone());
        // 2. See what commits GitHub has that we don't
        let mut missing_commits: Vec<(serde_json::Value, String)> = Vec::new();
        let local_head_id = local_seals.first().cloned();
        let mut remote_contains_local_head = false;

        for c in &commits {
            if is_dam_bootstrap_commit(c) {
                continue;
            }
            let Some(expected_sid) = remote_seal_id(c) else {
                continue;
            };

            if local_head_id.as_deref() == Some(expected_sid.as_str()) {
                remote_contains_local_head = true;
            }

            // Only active local ancestry is a history join. A seal downloaded by an earlier
            // non-forced pull is not active and must not block a later explicit --force pull.
            if pull_reached_local_ancestor(&expected_sid, &local_seals) {
                break;
            }

            missing_commits.push((c.clone(), expected_sid));
        }

        if missing_commits.is_empty() {
            if force {
                let remote_head = commits.iter().find_map(remote_seal_id);
                local_meta.latest_seal = remote_head;
                crate::commands::stream::save_meta(&local_meta);
                println!("--force selected the remote branch head for stream '{}'.", stream);
            } else {
                println!(
                    "✅ Local stream '{}' is already up to date with remote.",
                    stream
                );
            }
            return Ok(());
        }
        // 3. Check for divergence (We have local seals that remote doesn't know about)
        let valid_local_head = local_seals.first().cloned();
        let is_diverged = is_diverged_history(valid_local_head.is_some(), remote_contains_local_head);
        // 4. Download missing history objects and seals safely to disk first
        missing_commits.reverse();
        println!(
            "⬇️  Downloading {} missing DAM-formatted history commit(s)...",
            missing_commits.len()
        );
        fs::create_dir_all(".dam/seals")?;
        fs::create_dir_all(".dam/objects")?;

        let mut current_remote_seal_id = None;
        let mut tree_cache: HashMap<String, serde_json::Value> = HashMap::new();
        let mut pull_blob_cache = self.load_pull_blob_cache();
        let pull_started = Instant::now();
        let mut total_downloaded_blobs = 0usize;

        for (commit, new_seal_id) in missing_commits {
            let commit_sha = commit["sha"].as_str().unwrap();
            let raw_commit_msg = commit["commit"]["message"].as_str().unwrap().to_string();
            let commit_time = commit["commit"]["author"]["date"]
                .as_str()
                .unwrap()
                .to_string();

            let clean_msg = if let Some(idx) = raw_commit_msg.find("\n\n[dam:") {
                raw_commit_msg[..idx].to_string()
            } else {
                raw_commit_msg.clone()
            };

            // Avoid redundant GET /git/commits/{sha} when /commits already provided tree.sha.
            let tree_sha = if let Some(sha) = extract_commit_tree_sha(&commit) {
                sha.to_string()
            } else {
                let commit_obj_url = format!(
                    "https://api.github.com/repos/{}/{}/git/commits/{}",
                    self.owner, self.repo, commit_sha
                );
                println!("   ⬇️  Fetching tree metadata for commit {}...", commit_sha);
                let commit_obj_resp = self.get_retry(
                    &commit_obj_url,
                    Duration::from_secs(60),
                    &format!("commit metadata {}", &commit_sha[..commit_sha.len().min(8)]),
                )?;
                let commit_obj: serde_json::Value = commit_obj_resp.json()?;
                commit_obj["tree"]["sha"]
                    .as_str()
                    .ok_or("Invalid commit object returned from GitHub")?
                    .to_string()
            };

            let tree_url = format!(
                "https://api.github.com/repos/{}/{}/git/trees/{}?recursive=1",
                self.owner, self.repo, tree_sha
            );
            let tree_json = if let Some(cached) = tree_cache.get(&tree_sha) {
                cached.clone()
            } else {
                println!(
                    "   ⬇️  Downloading tree {} for commit {}...",
                    &tree_sha[..tree_sha.len().min(8)],
                    &commit_sha[..commit_sha.len().min(8)]
                );
                let tree_resp = self.get_retry(
                    &tree_url,
                    Duration::from_secs(90),
                    &format!("tree {}", &tree_sha[..tree_sha.len().min(8)]),
                )?;
                let json: serde_json::Value = tree_resp.json()?;
                tree_cache.insert(tree_sha.clone(), json.clone());
                json
            };

            let mut tree_entries: Vec<(String, String)> = Vec::new();
            let mut blob_shas: Vec<String> = Vec::new();

            if let Some(tree_arr) = tree_json["tree"].as_array() {
                for item in tree_arr {
                    if item["type"] != "blob" {
                        continue;
                    }
                    let path = item["path"].as_str().unwrap_or("").to_string();
                    if path.is_empty() || path.starts_with(".dam/") {
                        continue;
                    }
                    if let Some(blob_sha) = item["sha"].as_str() {
                        tree_entries.push((path, blob_sha.to_string()));
                        blob_shas.push(blob_sha.to_string());
                    }
                }
            }

            total_downloaded_blobs += self.download_missing_blobs(&blob_shas, &mut pull_blob_cache)?;

            let mut new_files = Vec::new();
            for (path, blob_sha) in tree_entries {
                if let Some(dam_hash) = pull_blob_cache.get(&blob_sha) {
                    new_files.push(FileEntry {
                        path,
                        hash: dam_hash.clone(),
                        is_dir: false,
                    });
                }
            }

            // If we aren't diverged, link to our previous local seal. Otherwise, build remote chain.
            let parent_chain = match current_remote_seal_id.clone() {
                Some(id) => vec![id],
                None => {
                    if !is_diverged {
                        valid_local_head
                            .clone()
                            .map(|seal_id| vec![seal_id])
                            .unwrap_or_default()
                    } else {
                        vec![]
                    }
                }
            };

            let new_seal = Seal {
                id: new_seal_id.clone(),
                message: clean_msg,
                timestamp: commit_time,
                files: new_files,
                stream: stream.to_string(),
                parents: parent_chain,
            };

            let path = format!(".dam/seals/{}.json", new_seal_id);
            fs::write(path, serde_json::to_string_pretty(&new_seal)?)?;
            current_remote_seal_id = Some(new_seal_id);
        }
        println!(
            "✓ Downloaded {} unique new blob(s) in {:.1}s.",
            total_downloaded_blobs,
            pull_started.elapsed().as_secs_f32()
        );
        // Divergent pulls retain the local pointer unless the caller explicitly forces remote.
        if is_diverged {
            if let (Some(local_id), Some(remote_id)) =
                (original_local_seal_id.as_ref(), current_remote_seal_id.as_ref())
            {
                let select_remote = force
                    || choose_divergent_timeline(stream, remote_id, local_id)
                        == DivergentTimelineChoice::Remote;
                if select_remote {
                    local_meta.latest_seal = Some(remote_id.clone());
                    if force {
                        println!("--force selected remote seal '{}' as active.", remote_id);
                        println!("The previous local seal '{}' remains in .dam/seals/.", local_id);
                    }
                }
            }
        } else {
            // Standard clean fast-forward update
            if let Some(id) = current_remote_seal_id {
                local_meta.latest_seal = Some(id);
            }
        }

        crate::commands::stream::save_meta(&local_meta);
        println!("✓ Sync operation finished for stream '{}'.", stream);
        Ok(())
    }

    fn list_pull_requests(&self) -> Result<Vec<PullRequestInfo>, Box<dyn Error>> {
        let url = format!(
            "https://api.github.com/repos/{}/{}/pulls?state=open&per_page=100",
            self.owner, self.repo
        );
        let resp = self.client.get(&url).send()?;
        if !resp.status().is_success() {
            return Err(format!(
                "Failed to list pull requests:\n{}",
                Self::format_api_response(resp)
            )
            .into());
        }

        let prs: Vec<serde_json::Value> = resp.json()?;
        Ok(prs
            .iter()
            .map(|p| PullRequestInfo {
                number: p["number"].as_u64().unwrap_or(0),
                title: p["title"].as_str().unwrap_or("").to_string(),
                author: p["user"]["login"].as_str().unwrap_or("unknown").to_string(),
                head_ref: p["head"]["ref"].as_str().unwrap_or("").to_string(),
            })
            .collect())
    }

    fn checkout_pull_request(&self, number: u64) -> Result<String, Box<dyn Error>> {
        let pr_url = format!(
            "https://api.github.com/repos/{}/{}/pulls/{}",
            self.owner, self.repo, number
        );
        let resp = self.client.get(&pr_url).send()?;
        if !resp.status().is_success() {
            return Err(format!(
                "Pull request #{} not found or inaccessible:\n{}",
                number,
                Self::format_api_response(resp)
            )
            .into());
        }

        let pr: serde_json::Value = resp.json()?;
        let head_sha = pr["head"]["sha"]
            .as_str()
            .ok_or("Pull request has no head commit")?
            .to_string();
        let head_ref = pr["head"]["ref"].as_str().unwrap_or("unknown").to_string();
        let title = pr["title"].as_str().unwrap_or("").to_string();

        println!(
            "📥 Fetching PR #{} ('{}', branch '{}')...",
            number, title, head_ref
        );

        let tree_url = format!(
            "https://api.github.com/repos/{}/{}/git/trees/{}?recursive=1",
            self.owner, self.repo, head_sha
        );
        let tree_json: serde_json::Value = self
            .get_retry(&tree_url, Duration::from_secs(90), &format!("PR #{} tree", number))?
            .json()?;

        fs::create_dir_all(".dam/objects")?;
        let mut tree_entries: Vec<(String, String)> = Vec::new();
        let mut blob_shas: Vec<String> = Vec::new();

        if let Some(tree_arr) = tree_json["tree"].as_array() {
            for item in tree_arr {
                if item["type"] != "blob" {
                    continue;
                }
                let path = item["path"].as_str().unwrap_or("").to_string();
                if path.is_empty() || path.starts_with(".dam/") {
                    continue;
                }
                let blob_sha = item["sha"].as_str().unwrap_or("");
                if !blob_sha.is_empty() {
                    tree_entries.push((path, blob_sha.to_string()));
                    blob_shas.push(blob_sha.to_string());
                }
            }
        }

        let mut pull_blob_cache = self.load_pull_blob_cache();
        self.download_missing_blobs(&blob_shas, &mut pull_blob_cache)?;

        let mut files = Vec::new();
        for (path, blob_sha) in tree_entries {
            if let Some(dam_hash) = pull_blob_cache.get(&blob_sha) {
                files.push(FileEntry {
                    path,
                    hash: dam_hash.clone(),
                    is_dir: false,
                });
            }
        }

        let stream_name = format!("pr-{}", number);
        let seal_id = format!("seal_pr{}", &head_sha[..head_sha.len().min(8)]);

        let seal = Seal {
            id: seal_id.clone(),
            message: format!("Checked out PR #{}: {}", number, title),
            timestamp: Utc::now().to_rfc3339(),
            files,
            stream: stream_name.clone(),
            parents: vec![],
        };
        fs::write(
            format!(".dam/seals/{}.json", seal_id),
            serde_json::to_string_pretty(&seal)?,
        )?;

        let mut meta = crate::commands::stream::get_or_create_meta(&stream_name);
        meta.latest_seal = Some(seal_id);
        meta.description = Some(format!("Checked out from PR #{} ({})", number, head_ref));
        crate::commands::stream::save_meta(&meta);

        Ok(stream_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_git_tree_paths_across_platforms() {
        assert_eq!(normalize_git_path("./src\\main.rs"), "src/main.rs");
        assert_eq!(normalize_git_path(".\\./nested\\file.txt"), "nested/file.txt");
        assert_eq!(normalize_git_path("/leading/slash.rs"), "leading/slash.rs");
        assert_eq!(normalize_git_path("clean/path.toml"), "clean/path.toml");
    }

    #[test]
    fn detects_empty_repository_conflict_status() {
        assert!(is_empty_repo_status(reqwest::StatusCode::CONFLICT));
        assert!(!is_empty_repo_status(reqwest::StatusCode::OK));
        assert!(!is_empty_repo_status(reqwest::StatusCode::NOT_FOUND));
    }

    #[test]
    fn post_retry_policy_does_not_retry_not_found() {
        assert!(!is_retryable_post_status(
            reqwest::StatusCode::NOT_FOUND,
            false,
            None,
            "not found"
        ));
        assert!(is_retryable_post_status(
            reqwest::StatusCode::CONFLICT,
            false,
            None,
            "conflict"
        ));
        assert!(is_retryable_post_status(
            reqwest::StatusCode::FORBIDDEN,
            false,
            Some(2),
            "secondary rate limit"
        ));
        assert!(!is_retryable_post_status(
            reqwest::StatusCode::FORBIDDEN,
            true,
            None,
            "rate limit"
        ));
    }

    #[test]
    fn tree_not_found_error_includes_configuration_guidance() {
        let error = format_post_failure(
            "tree creation",
            reqwest::StatusCode::NOT_FOUND,
            "HTTP 404 Not Found",
        );
        assert!(error.contains("not retried"));
        assert!(error.contains("workflow"));
        assert!(error.contains("base tree"));
    }

    #[test]
    fn remote_tree_deletion_preserves_dam_bootstrap_marker() {
        let active = HashSet::new();
        assert!(!should_delete_remote_path(".dam_keep", &active));
        assert!(!should_delete_remote_path(".dam/CURRENT", &active));
        assert!(should_delete_remote_path("obsolete.txt", &active));
        assert!(!should_delete_remote_path(
            "still-here.txt",
            &HashSet::from(["still-here.txt".to_string()])
        ));
    }

    #[test]
    fn extracts_tree_sha_directly_from_commit_list_entry() {
        let entry = serde_json::json!({
            "sha": "abc12345",
            "commit": {
                "message": "Initial seal\n\n[dam:seal_001]",
                "tree": { "sha": "deadbeef1234567890" }
            }
        });
        assert_eq!(extract_commit_tree_sha(&entry), Some("deadbeef1234567890"));
        assert_eq!(extract_commit_tree_sha(&serde_json::json!({})), None);
    }

    #[test]
    fn extracts_remote_head_tree_for_non_dam_bootstrap_commit() {
        let commits = vec![serde_json::json!({
            "sha": "commit-sha",
            "commit": {
                "message": "Initialize DAM Reservoir",
                "tree": { "sha": "tree-containing-dam-keep" }
            }
        })];
        assert_eq!(
            extract_commit_head_shas(&commits),
            Some((
                "commit-sha".to_string(),
                "tree-containing-dam-keep".to_string()
            ))
        );
        assert_eq!(
            extract_commit_head_shas(&[serde_json::json!({ "sha": "commit-without-tree" })]),
            None
        );
        assert_eq!(extract_commit_head_shas(&[]), None);
    }

    #[test]
    fn bootstrap_commit_is_not_counted_as_a_remote_seal() {
        let bootstrap = serde_json::json!({
            "sha": "bootstrap-sha",
            "commit": { "message": "Initialize DAM Reservoir" }
        });
        assert!(is_dam_bootstrap_commit(&bootstrap));
        assert_eq!(remote_seal_id(&bootstrap), None);

        let dam_commit = serde_json::json!({
            "sha": "dam-sha",
            "commit": { "message": "first seal\n\n[dam:seal_001]" }
        });
        assert_eq!(remote_seal_id(&dam_commit).as_deref(), Some("seal_001"));
    }

    #[test]
    fn absent_local_head_has_zero_local_seals() {
        assert!(count_local_seal_chain(None).is_empty());
    }

    #[test]
    fn only_a_remote_history_missing_the_local_head_is_divergent() {
        assert!(!is_diverged_history(false, false));
        assert!(!is_diverged_history(true, true));
        assert!(is_diverged_history(true, false));
    }

    #[test]
    fn parses_interactive_divergent_timeline_choices() {
        assert_eq!(
            parse_divergent_timeline_choice("1\n"),
            Some(DivergentTimelineChoice::Remote)
        );
        assert_eq!(
            parse_divergent_timeline_choice("2"),
            Some(DivergentTimelineChoice::Local)
        );
        assert_eq!(parse_divergent_timeline_choice(""), None);
        assert_eq!(parse_divergent_timeline_choice("3"), None);
    }

    #[test]
    fn downloaded_seal_outside_active_chain_is_not_a_history_join() {
        let active_chain = vec!["local-head".to_string(), "common-base".to_string()];
        assert!(pull_reached_local_ancestor("common-base", &active_chain));
        assert!(!pull_reached_local_ancestor("downloaded-remote", &active_chain));
    }

    #[test]
    fn file_diff_classifies_added_removed_changed_and_identical_files() {
        let local = HashMap::from([
            ("added.txt".to_string(), "hash-added".to_string()),
            ("changed.txt".to_string(), "hash-new".to_string()),
            ("same.txt".to_string(), "hash-same".to_string()),
        ]);
        let remote = HashMap::from([
            ("changed.txt".to_string(), "sha-old".to_string()),
            ("remote-only.txt".to_string(), "sha-remote".to_string()),
            ("same.txt".to_string(), "sha-same".to_string()),
        ]);
        let cache = HashMap::from([("hash-same".to_string(), "sha-same".to_string())]);
        assert_eq!(
            classify_file_diff(&local, &remote, &cache),
            vec![
                ('+', "added.txt".to_string()),
                ('~', "changed.txt".to_string()),
                ('-', "remote-only.txt".to_string()),
            ]
        );
    }

    #[test]
    fn deduplicates_upload_hashes_and_skips_cached_blobs() {
        let files = vec![
            FileEntry {
                path: "a.txt".to_string(),
                hash: "h1".to_string(),
                is_dir: false,
            },
            FileEntry {
                path: "copy_of_a.txt".to_string(),
                hash: "h1".to_string(),
                is_dir: false,
            },
            FileEntry {
                path: "cached.txt".to_string(),
                hash: "h_cached".to_string(),
                is_dir: false,
            },
            FileEntry {
                path: "./sub\\b.txt".to_string(),
                hash: "h2".to_string(),
                is_dir: false,
            },
        ];
        let mut cache = HashMap::new();
        cache.insert("h_cached".to_string(), "gh_sha_existing".to_string());

        let targets = collect_unique_upload_hashes(&files, &cache);
        assert_eq!(
            targets,
            vec![
                ("h1".to_string(), "a.txt".to_string()),
                ("h2".to_string(), "sub/b.txt".to_string()),
            ]
        );
    }

    #[test]
    fn deduplicates_download_shas_and_reuses_local_objects() {
        let tmp_dir = std::env::temp_dir().join(format!("dam_issue60_objs_{}", std::process::id()));
        fs::create_dir_all(&tmp_dir).expect("create temp objects dir");
        fs::write(tmp_dir.join("dam_hash_1"), b"cached-object").expect("write cached obj");

        let mut pull_cache = HashMap::new();
        pull_cache.insert("blob_cached_present".to_string(), "dam_hash_1".to_string());
        pull_cache.insert("blob_cached_missing_disk".to_string(), "dam_hash_gone".to_string());

        let shas = vec![
            "blob_cached_present".to_string(),
            "blob_new".to_string(),
            "blob_new".to_string(),
            "blob_cached_missing_disk".to_string(),
            "".to_string(),
        ];

        let missing = collect_unique_download_shas(&shas, &pull_cache, &tmp_dir);
        assert_eq!(
            missing,
            vec![
                "blob_new".to_string(),
                "blob_cached_missing_disk".to_string(),
            ]
        );

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}