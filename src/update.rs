use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, IsTerminal, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use tempfile::{Builder as TempBuilder, NamedTempFile};
use toml_edit::DocumentMut;

use crate::error::SyncError;
use crate::fs_utils;
use crate::versions::SemVer;

pub const DEFAULT_REPO_URL: &str = "https://github.com/danhnguyen129/harness-sync.git";
pub const BINARY_NAME: &str = "harness-sync";

#[cfg(windows)]
pub const BINARY_FILE_NAME: &str = "harness-sync.exe";
#[cfg(not(windows))]
pub const BINARY_FILE_NAME: &str = "harness-sync";

pub const CURRENT_VERSION: &str = env!("HARNESS_SYNC_EFFECTIVE_VERSION");
pub const CLI_VERSION: &str = env!("HARNESS_SYNC_VERSION_STRING");

const ENV_GIT_SHA: &str = env!("HARNESS_SYNC_GIT_SHA");
const ENV_GIT_SHORT_SHA: &str = env!("HARNESS_SYNC_GIT_SHORT_SHA");

pub fn current_git_sha() -> Option<&'static str> {
    if ENV_GIT_SHA.is_empty() {
        None
    } else {
        Some(ENV_GIT_SHA)
    }
}

pub fn current_git_short_sha() -> Option<&'static str> {
    if ENV_GIT_SHORT_SHA.is_empty() {
        None
    } else {
        Some(ENV_GIT_SHORT_SHA)
    }
}

#[derive(Debug, Clone)]
pub struct UpdateOptions {
    pub repo_url: String,
    pub git_ref: Option<String>,
    pub latest_tag: bool,
    pub install_dir: Option<PathBuf>,
    pub check_only: bool,
    pub force: bool,
    pub json: bool,
    pub verbose: bool,
    pub quiet: bool,
}

impl Default for UpdateOptions {
    fn default() -> Self {
        Self {
            repo_url: DEFAULT_REPO_URL.to_string(),
            git_ref: None,
            latest_tag: false,
            install_dir: None,
            check_only: false,
            force: false,
            json: false,
            verbose: false,
            quiet: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStatus {
    AlreadyUpToDate,
    UpdateAvailable,
    Updated,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateReport {
    pub status: UpdateStatus,
    pub repo_url: String,
    pub target_ref: String,
    pub target_sha: String,
    pub target_short_sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed_version_output: Option<String>,
    pub install_path: PathBuf,
    pub forced: bool,
    pub check_only: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteRefListing {
    pub default_branch: Option<String>,
    pub head_sha: Option<String>,
    pub branches: BTreeMap<String, String>,
    pub tags: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRemoteTarget {
    pub ref_name: String,
    pub commit_sha: String,
    pub matching_tag: Option<String>,
    pub latest_tag: Option<String>,
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(7).collect()
}

fn is_valid_hex_sha(s: &str, min_len: usize) -> bool {
    let trimmed = s.trim();
    trimmed.len() >= min_len
        && trimmed.len() <= 40
        && trimmed.chars().all(|c| c.is_ascii_hexdigit())
}

/// Parse `git ls-remote --symref <repo>` stdout into HEAD symref, branches, and tags.
///
/// Peeled tag lines (`refs/tags/<name>^{}`) always take precedence over unpeeled tag
/// object SHAs (`refs/tags/<name>`) regardless of the order they appear in.
pub fn parse_ls_remote_output(stdout: &str) -> RemoteRefListing {
    let mut listing = RemoteRefListing::default();
    let mut peeled_tags = BTreeSet::new();

    for line in stdout.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let Some((left, ref_part)) = line.split_once('\t') else {
            continue;
        };
        let left = left.trim();
        let ref_part = ref_part.trim();

        if ref_part == "HEAD" {
            if let Some(target_ref) = left.strip_prefix("ref:") {
                let target_ref = target_ref.trim();
                if let Some(branch) = target_ref.strip_prefix("refs/heads/") {
                    listing.default_branch = Some(branch.to_string());
                }
            } else if is_valid_hex_sha(left, 7) {
                listing.head_sha = Some(left.to_ascii_lowercase());
            }
            continue;
        }

        if !is_valid_hex_sha(left, 7) {
            continue;
        }
        let sha = left.to_ascii_lowercase();

        if let Some(branch) = ref_part.strip_prefix("refs/heads/") {
            listing.branches.insert(branch.to_string(), sha);
        } else if let Some(tag_peeled) = ref_part.strip_prefix("refs/tags/") {
            if let Some(tag) = tag_peeled.strip_suffix("^{}") {
                peeled_tags.insert(tag.to_string());
                listing.tags.insert(tag.to_string(), sha);
            } else if !peeled_tags.contains(tag_peeled) {
                listing.tags.insert(tag_peeled.to_string(), sha);
            }
        }
    }

    listing
}

/// Parse an exact stable semantic version tag (`vX.Y.Z` or `X.Y.Z`, no prerelease/build suffix).
pub fn parse_semver_tag(tag: &str) -> Option<SemVer> {
    let trimmed = tag.trim().trim_start_matches(['v', 'V']);
    if trimmed.is_empty() || trimmed.contains('-') || trimmed.contains('+') {
        return None;
    }
    let mut parts = trimmed.split('.');
    let (Some(maj), Some(min), Some(pat), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let (Ok(major), Ok(minor), Ok(patch)) = (maj.parse(), min.parse(), pat.parse()) else {
        return None;
    };
    Some(SemVer::new(major, minor, patch))
}

fn pick_highest_semver_tag<'a, I>(tags: I) -> Option<String>
where
    I: IntoIterator<Item = &'a str>,
{
    tags.into_iter()
        .filter_map(|name| parse_semver_tag(name).map(|ver| (ver, name.starts_with('v'), name)))
        .max_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(b.2)))
        .map(|(_, _, name)| name.to_string())
}

fn format_available_refs(listing: &RemoteRefListing) -> String {
    let mut refs: Vec<String> = Vec::new();
    for branch in listing.branches.keys() {
        refs.push(branch.clone());
    }
    for tag in listing.tags.keys() {
        if !refs.contains(tag) {
            refs.push(tag.clone());
        }
    }
    if refs.is_empty() {
        return "(none)".to_string();
    }
    if refs.len() <= 8 {
        refs.join(", ")
    } else {
        let head = refs[..8].join(", ");
        format!("{head}, ... (+{} more)", refs.len() - 8)
    }
}

/// Select the branch/tag/commit to check or install from a parsed `git ls-remote` listing.
pub fn select_remote_target(
    listing: &RemoteRefListing,
    requested_ref: Option<&str>,
    latest_tag: bool,
) -> Result<ResolvedRemoteTarget, SyncError> {
    let repo_latest_tag = pick_highest_semver_tag(listing.tags.keys().map(String::as_str));

    let (ref_name, commit_sha, explicit_tag) = if latest_tag {
        let Some(tag_name) = repo_latest_tag.clone() else {
            return Err(SyncError::UpdateFailed(
                "no stable semver tags (e.g. v0.2.0) exist in the remote repository; omit --latest-tag or pass --ref <branch>".to_string(),
            ));
        };
        let sha = listing
            .tags
            .get(&tag_name)
            .cloned()
            .ok_or_else(|| SyncError::UpdateFailed(format!("tag '{tag_name}' disappeared")))?;
        (tag_name.clone(), sha, Some(tag_name))
    } else if let Some(raw_ref) = requested_ref {
        let req = raw_ref.trim();
        if req.is_empty() {
            return Err(SyncError::UpdateFailed(
                "--ref value cannot be empty".to_string(),
            ));
        }
        if let Some(tag_name) = req.strip_prefix("refs/tags/") {
            let Some(sha) = listing.tags.get(tag_name) else {
                return Err(SyncError::UpdateFailed(format!(
                    "tag '{tag_name}' not found in remote repository (available refs: {})",
                    format_available_refs(listing)
                )));
            };
            (
                tag_name.to_string(),
                sha.clone(),
                Some(tag_name.to_string()),
            )
        } else if let Some(branch_name) = req.strip_prefix("refs/heads/") {
            let Some(sha) = listing.branches.get(branch_name) else {
                return Err(SyncError::UpdateFailed(format!(
                    "branch '{branch_name}' not found in remote repository (available refs: {})",
                    format_available_refs(listing)
                )));
            };
            (branch_name.to_string(), sha.clone(), None)
        } else if req == "HEAD" {
            let Some(ref sha) = listing.head_sha else {
                return Err(SyncError::UpdateFailed(format!(
                    "HEAD ref not found in remote repository (available refs: {})",
                    format_available_refs(listing)
                )));
            };
            ("HEAD".to_string(), sha.clone(), None)
        } else if let Some(sha) = listing.tags.get(req) {
            (req.to_string(), sha.clone(), Some(req.to_string()))
        } else if let Some(sha) = listing.branches.get(req) {
            (req.to_string(), sha.clone(), None)
        } else {
            return Err(SyncError::UpdateFailed(format!(
                "ref '{req}' not found in remote repository (available refs: {})",
                format_available_refs(listing)
            )));
        }
    } else if let Some(def) = listing
        .default_branch
        .as_ref()
        .filter(|b| listing.branches.contains_key(*b))
    {
        let sha = listing.branches[def].clone();
        (def.clone(), sha, None)
    } else if let Some(sha) = listing.branches.get("main") {
        ("main".to_string(), sha.clone(), None)
    } else if let Some(ref sha) = listing.head_sha {
        ("HEAD".to_string(), sha.clone(), None)
    } else {
        return Err(SyncError::UpdateFailed(
            "remote repository has no HEAD, main branch, or resolvable refs".to_string(),
        ));
    };

    let matching_tag = pick_highest_semver_tag(
        listing
            .tags
            .iter()
            .filter(|(_, tag_sha)| sha_matches(tag_sha, &commit_sha))
            .map(|(name, _)| name.as_str()),
    )
    .or(explicit_tag);

    Ok(ResolvedRemoteTarget {
        ref_name,
        commit_sha,
        matching_tag,
        latest_tag: repo_latest_tag,
    })
}

/// Extract `(version, commit_sha)` from `<binary> --version` output such as
/// `"harness-sync 0.1.0 (5b7ad0e)"`.
pub fn parse_version_and_sha(output: &str) -> (Option<String>, Option<String>) {
    let version = SemVer::parse_from_output(output).map(|v| v.to_string());
    let mut sha = None;

    let mut rest = output;
    while let Some(open_idx) = rest.find('(') {
        let after_open = &rest[open_idx + 1..];
        let Some(close_idx) = after_open.find(')') else {
            break;
        };
        let inside = after_open[..close_idx].trim();
        if is_valid_hex_sha(inside, 7) {
            sha = Some(inside.to_ascii_lowercase());
            break;
        }
        rest = &after_open[close_idx + 1..];
    }

    (version, sha)
}

/// Compare two commit SHA strings (short or full hex prefixes, minimum 7 hex chars).
pub fn sha_matches(installed: &str, remote: &str) -> bool {
    let a = installed.trim().to_ascii_lowercase();
    let b = remote.trim().to_ascii_lowercase();
    if !is_valid_hex_sha(&a, 7) || !is_valid_hex_sha(&b, 7) {
        return false;
    }
    b.starts_with(&a) || a.starts_with(&b)
}

/// Detect whether `path` is a binary inside a Cargo `target/` build directory
/// (such as `target/debug/harness-sync`, `target/release/harness-sync`,
/// `target/<triple>/debug/...`, or `target/.../deps/...`).
pub fn is_cargo_target_binary(path: &Path) -> bool {
    let comps: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_string()),
            _ => None,
        })
        .collect();

    for (idx, comp) in comps.iter().enumerate() {
        if comp != "target" {
            continue;
        }
        let tail = &comps[idx + 1..];
        if tail.is_empty() {
            continue;
        }
        if matches!(tail[0].as_str(), "debug" | "release") {
            return true;
        }
        if tail.len() >= 2 && matches!(tail[1].as_str(), "debug" | "release") {
            return true;
        }
        if tail.iter().any(|c| c == "deps") {
            return true;
        }
    }
    false
}

fn dir_on_path(dir: &Path, path_env: Option<&OsStr>) -> bool {
    let Some(raw_path) = path_env else {
        return false;
    };
    env::split_paths(raw_path).any(|entry| fs_utils::is_same_path(&entry, dir))
}

/// Resolve the destination binary file path and an optional informational note.
pub fn resolve_install_path(
    explicit_dir: Option<&Path>,
    current_exe: Option<&Path>,
    home_dir: Option<&Path>,
    path_env: Option<&OsStr>,
) -> Result<(PathBuf, Option<String>), SyncError> {
    if let Some(dir) = explicit_dir {
        return Ok((dir.join(BINARY_FILE_NAME), None));
    }

    if let Some(exe) = current_exe {
        if !is_cargo_target_binary(exe) {
            return Ok((exe.to_path_buf(), None));
        }
    }

    let home = home_dir.ok_or(SyncError::HomeDirNotFound)?;
    let local_bin = home.join(".local").join("bin");
    let cargo_bin = home.join(".cargo").join("bin");
    let chosen_dir = if dir_on_path(&local_bin, path_env) {
        local_bin
    } else {
        cargo_bin
    };

    let note = if current_exe.is_some_and(is_cargo_target_binary) {
        format!(
            "Running from a Cargo build directory; targeting {} (pass --install-dir to override).",
            chosen_dir.display()
        )
    } else {
        format!(
            "Could not resolve current executable path; targeting {}.",
            chosen_dir.display()
        )
    };

    Ok((chosen_dir.join(BINARY_FILE_NAME), Some(note)))
}

fn configure_git_command(cmd: &mut Command) {
    if !io::stdin().is_terminal() {
        cmd.env("GIT_TERMINAL_PROMPT", "0");
    }
}

fn ensure_git_available() -> Result<(), SyncError> {
    let mut cmd = Command::new("git");
    cmd.arg("--version");
    configure_git_command(&mut cmd);
    let output = cmd.output().map_err(|err| {
        SyncError::UpdateFailed(format!(
            "`git` is required to check and clone updates ({err}); install Git and retry"
        ))
    })?;
    if !output.status.success() {
        return Err(SyncError::UpdateFailed(
            "`git --version` failed; ensure Git is properly installed".to_string(),
        ));
    }
    Ok(())
}

fn fetch_remote_refs(repo_url: &str) -> Result<RemoteRefListing, SyncError> {
    let mut cmd = Command::new("git");
    cmd.args(["ls-remote", "--symref", repo_url]);
    configure_git_command(&mut cmd);

    let output = cmd
        .output()
        .map_err(|err| SyncError::UpdateFailed(format!("failed to invoke git ls-remote: {err}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(SyncError::UpdateFailed(format!(
            "failed to query remote refs from '{repo_url}': {}",
            if stderr.is_empty() {
                format!("git exited with {}", output.status)
            } else {
                stderr
            }
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_ls_remote_output(&stdout))
}

fn resolve_cargo_executable_and_path(
    home_dir: Option<&Path>,
    path_env: Option<&OsStr>,
) -> Result<(PathBuf, Option<OsString>), SyncError> {
    let cargo_file = if cfg!(windows) { "cargo.exe" } else { "cargo" };

    let mut found_in_path = None;
    if let Some(raw_path) = path_env {
        for dir in env::split_paths(raw_path) {
            let candidate = dir.join(cargo_file);
            if candidate.is_file() {
                found_in_path = Some(candidate);
                break;
            }
        }
    }

    let fallback_dir = home_dir.map(|h| h.join(".cargo").join("bin"));
    let fallback_cargo = fallback_dir
        .as_ref()
        .map(|d| d.join(cargo_file))
        .filter(|p| p.is_file());

    let cargo_bin = found_in_path.or(fallback_cargo).ok_or_else(|| {
        SyncError::UpdateFailed(
            "`cargo` was not found on PATH or in ~/.cargo/bin; install Rust from https://rustup.rs to build updates from source"
                .to_string(),
        )
    })?;

    let mut path_entries: Vec<PathBuf> = path_env
        .map(|raw| env::split_paths(raw).collect())
        .unwrap_or_default();
    if let Some(ref extra_dir) = fallback_dir {
        if extra_dir.is_dir()
            && !path_entries
                .iter()
                .any(|p| fs_utils::is_same_path(p, extra_dir))
        {
            path_entries.insert(0, extra_dir.clone());
        }
    }
    let merged_path = env::join_paths(path_entries).ok();

    Ok((cargo_bin, merged_path))
}

fn clone_repo(repo_url: &str, ref_name: &str, dest_dir: &Path) -> Result<(), SyncError> {
    let mut cmd = Command::new("git");
    cmd.args(["clone", "--depth", "1"]);
    // For bare local paths on disk, --no-local activates shallow cloning cleanly without warnings.
    if !repo_url.contains("://") && Path::new(repo_url).exists() {
        cmd.arg("--no-local");
    }
    if ref_name != "HEAD" {
        cmd.args(["--branch", ref_name, "--single-branch"]);
    }
    cmd.arg(repo_url).arg(dest_dir);
    configure_git_command(&mut cmd);

    let output = cmd
        .output()
        .map_err(|err| SyncError::UpdateFailed(format!("failed to invoke git clone: {err}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(SyncError::UpdateFailed(format!(
            "git clone of '{repo_url}' (ref '{ref_name}') failed: {}",
            if stderr.is_empty() {
                format!("git exited with {}", output.status)
            } else {
                stderr
            }
        )));
    }
    Ok(())
}

fn read_manifest_package_version(clone_dir: &Path) -> Result<Option<String>, SyncError> {
    let manifest_path = clone_dir.join("Cargo.toml");
    let raw = fs::read_to_string(&manifest_path).map_err(|e| SyncError::io(&manifest_path, e))?;
    let doc = raw
        .parse::<DocumentMut>()
        .map_err(|e| SyncError::toml_parse(&manifest_path, e))?;
    Ok(doc
        .get("package")
        .and_then(|p| p.get("version"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string()))
}

fn tail_lines(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= max_lines {
        lines.join("\n")
    } else {
        lines[lines.len() - max_lines..].join("\n")
    }
}

/// Choose the reported built version as the higher SemVer of the cloned
/// `Cargo.toml` package version and the matching release tag (if any).
pub fn resolve_built_version(
    manifest_version: Option<&str>,
    matching_tag: Option<&str>,
) -> Option<String> {
    let manifest_ver = manifest_version.and_then(SemVer::parse_from_output);
    let tag_ver = matching_tag.and_then(parse_semver_tag);
    match (manifest_ver, tag_ver) {
        (Some(m), Some(t)) => Some(m.max(t).to_string()),
        (Some(m), None) => Some(m.to_string()),
        (None, Some(t)) => Some(t.to_string()),
        (None, None) => None,
    }
}

fn build_release_binary(
    clone_dir: &Path,
    cargo_bin: &Path,
    child_path: Option<&OsStr>,
    release_version: Option<&str>,
) -> Result<PathBuf, SyncError> {
    let mut cmd = Command::new(cargo_bin);
    cmd.current_dir(clone_dir);
    cmd.args(["build", "--release"]);
    if clone_dir.join("Cargo.lock").is_file() {
        cmd.arg("--locked");
    }
    cmd.args(["--bin", BINARY_NAME]);
    if let Some(p) = child_path {
        cmd.env("PATH", p);
    }
    if let Some(ver) = release_version {
        cmd.env("HARNESS_SYNC_RELEASE_VERSION", ver);
    }

    let output = cmd.output().map_err(|err| {
        SyncError::UpdateFailed(format!("failed to run `{}`: {err}", cargo_bin.display()))
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail = tail_lines(stderr.trim(), 20);
        return Err(SyncError::UpdateFailed(format!(
            "cargo build --release failed ({}):\n{tail}",
            output.status
        )));
    }

    let target_dir = match env::var_os("CARGO_TARGET_DIR") {
        Some(raw) if !raw.is_empty() => {
            let p = PathBuf::from(raw);
            if p.is_absolute() {
                p
            } else {
                clone_dir.join(p)
            }
        }
        _ => clone_dir.join("target"),
    };

    let built_bin = target_dir.join("release").join(BINARY_FILE_NAME);
    if !built_bin.is_file() {
        return Err(SyncError::UpdateFailed(format!(
            "expected compiled binary at {} after cargo build --release, but it was not found",
            built_bin.display()
        )));
    }
    Ok(built_bin)
}

fn install_binary_atomically(built_bin: &Path, install_path: &Path) -> Result<(), SyncError> {
    let dest_dir = install_path.parent().ok_or_else(|| {
        SyncError::UpdateFailed(format!(
            "invalid install path without parent directory: {}",
            install_path.display()
        ))
    })?;
    fs::create_dir_all(dest_dir).map_err(|e| SyncError::io(dest_dir, e))?;

    let mut tmp = NamedTempFile::new_in(dest_dir).map_err(|e| SyncError::io(dest_dir, e))?;
    let mut src = File::open(built_bin).map_err(|e| SyncError::io(built_bin, e))?;
    io::copy(&mut src, &mut tmp).map_err(|e| SyncError::io(install_path, e))?;
    tmp.flush().map_err(|e| SyncError::io(install_path, e))?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| SyncError::io(install_path, e))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o755);
        fs::set_permissions(tmp.path(), perms).map_err(|e| SyncError::io(tmp.path(), e))?;
    }

    #[cfg(windows)]
    {
        let backup = install_path.with_extension("exe.old");
        let _ = fs::remove_file(&backup);
        if install_path.exists() {
            fs::rename(install_path, &backup).map_err(|e| SyncError::io(install_path, e))?;
        }
        match tmp.persist(install_path) {
            Ok(_) => {
                let _ = fs::remove_file(&backup);
                return Ok(());
            }
            Err(e) => {
                let _ = fs::rename(&backup, install_path);
                return Err(SyncError::io(install_path, e.error));
            }
        }
    }

    #[cfg(not(windows))]
    {
        tmp.persist(install_path)
            .map_err(|e| SyncError::io(install_path, e.error))?;
        Ok(())
    }
}

fn probe_binary_version_output(bin: &Path) -> Option<String> {
    let output = Command::new(bin).arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !stdout.is_empty() {
        Some(stdout)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        (!stderr.is_empty()).then_some(stderr)
    }
}

/// Check for and optionally install the latest `harness-sync` release from Git source.
pub fn run_update(opts: &UpdateOptions) -> Result<UpdateReport, SyncError> {
    let show_progress = !opts.quiet && !opts.json;
    if show_progress {
        eprintln!("==> Checking remote refs from {}...", opts.repo_url);
    }

    ensure_git_available()?;
    let listing = fetch_remote_refs(&opts.repo_url)?;
    let target = select_remote_target(&listing, opts.git_ref.as_deref(), opts.latest_tag)?;

    let current_exe_raw = env::current_exe().ok();
    let current_exe = current_exe_raw
        .as_deref()
        .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
    let home_dir = dirs::home_dir();
    let path_env = env::var_os("PATH");

    let (install_path, resolve_note) = resolve_install_path(
        opts.install_dir.as_deref(),
        current_exe.as_deref(),
        home_dir.as_deref(),
        path_env.as_deref(),
    )?;

    let mut notes = Vec::new();
    if let Some(note) = resolve_note {
        notes.push(note);
    }

    let (previous_version, previous_sha) = if current_exe
        .as_deref()
        .is_some_and(|exe| fs_utils::is_same_path(exe, &install_path))
    {
        (
            Some(CURRENT_VERSION.to_string()),
            current_git_sha().map(str::to_string),
        )
    } else if install_path.is_file() {
        if let Some(raw_ver) = probe_binary_version_output(&install_path) {
            parse_version_and_sha(&raw_ver)
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };

    let already_matches = previous_sha
        .as_deref()
        .is_some_and(|sha| sha_matches(sha, &target.commit_sha));

    if already_matches && !opts.force {
        return Ok(UpdateReport {
            status: UpdateStatus::AlreadyUpToDate,
            repo_url: opts.repo_url.clone(),
            target_ref: target.ref_name,
            target_short_sha: short_sha(&target.commit_sha),
            target_sha: target.commit_sha,
            target_tag: target.matching_tag,
            latest_tag: target.latest_tag,
            previous_version,
            previous_sha,
            new_version: None,
            installed_version_output: None,
            install_path,
            forced: opts.force,
            check_only: opts.check_only,
            notes,
        });
    }

    if opts.check_only {
        return Ok(UpdateReport {
            status: UpdateStatus::UpdateAvailable,
            repo_url: opts.repo_url.clone(),
            target_ref: target.ref_name,
            target_short_sha: short_sha(&target.commit_sha),
            target_sha: target.commit_sha,
            target_tag: target.matching_tag,
            latest_tag: target.latest_tag,
            previous_version,
            previous_sha,
            new_version: None,
            installed_version_output: None,
            install_path,
            forced: opts.force,
            check_only: true,
            notes,
        });
    }

    let (cargo_bin, merged_path) =
        resolve_cargo_executable_and_path(home_dir.as_deref(), path_env.as_deref())?;

    let tmp_dir = TempBuilder::new()
        .prefix("harness-sync-update-")
        .tempdir()
        .map_err(|e| SyncError::UpdateFailed(format!("failed to create temp directory: {e}")))?;
    let clone_dir = tmp_dir.path().join("src");

    if show_progress {
        eprintln!(
            "==> Cloning {} ({} @ {})...",
            opts.repo_url,
            target.ref_name,
            short_sha(&target.commit_sha)
        );
    }
    clone_repo(&opts.repo_url, &target.ref_name, &clone_dir)?;

    let manifest_version = read_manifest_package_version(&clone_dir)?;
    let tag_ver = target
        .matching_tag
        .as_deref()
        .and_then(parse_semver_tag)
        .map(|v| v.to_string());
    let new_version =
        resolve_built_version(manifest_version.as_deref(), target.matching_tag.as_deref());

    if show_progress {
        eprintln!("==> Building {BINARY_NAME} in release mode (this may take a moment)...");
    }
    let built_bin = build_release_binary(
        &clone_dir,
        &cargo_bin,
        merged_path.as_deref(),
        tag_ver.as_deref(),
    )?;

    if show_progress {
        eprintln!("==> Installing to {}...", install_path.display());
    }
    install_binary_atomically(&built_bin, &install_path)?;

    let installed_version_output =
        Some(probe_binary_version_output(&install_path).ok_or_else(|| {
            SyncError::UpdateFailed(format!(
                "installed binary at {} failed `--version` verification",
                install_path.display()
            ))
        })?);

    if let Some(dest_dir) = install_path.parent() {
        if !dir_on_path(dest_dir, path_env.as_deref()) {
            notes.push(format!(
                "{} is not currently in your PATH; add `export PATH=\"{}:$PATH\"` to your shell profile.",
                dest_dir.display(),
                dest_dir.display()
            ));
        }
    }

    Ok(UpdateReport {
        status: UpdateStatus::Updated,
        repo_url: opts.repo_url.clone(),
        target_ref: target.ref_name,
        target_short_sha: short_sha(&target.commit_sha),
        target_sha: target.commit_sha,
        target_tag: target.matching_tag,
        latest_tag: target.latest_tag,
        previous_version,
        previous_sha,
        new_version,
        installed_version_output,
        install_path,
        forced: opts.force,
        check_only: false,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ls_remote_symref_branches_and_peeled_tags() {
        let sample = "\
ref: refs/heads/main\tHEAD
1111111111111111111111111111111111111111\tHEAD
1111111111111111111111111111111111111111\trefs/heads/main
2222222222222222222222222222222222222222\trefs/heads/feat/next
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\trefs/tags/v0.2.0
bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\trefs/tags/v0.2.0^{}
cccccccccccccccccccccccccccccccccccccccc\trefs/tags/v0.3.0^{}
dddddddddddddddddddddddddddddddddddddddd\trefs/tags/v0.3.0
";
        let listing = parse_ls_remote_output(sample);
        assert_eq!(listing.default_branch.as_deref(), Some("main"));
        assert_eq!(
            listing.head_sha.as_deref(),
            Some("1111111111111111111111111111111111111111")
        );
        assert_eq!(
            listing.branches.get("feat/next").map(String::as_str),
            Some("2222222222222222222222222222222222222222")
        );
        // Peeled commit SHA wins regardless of whether ^{} appears before or after the tag object line.
        assert_eq!(
            listing.tags.get("v0.2.0").map(String::as_str),
            Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
        assert_eq!(
            listing.tags.get("v0.3.0").map(String::as_str),
            Some("cccccccccccccccccccccccccccccccccccccccc")
        );
    }

    #[test]
    fn parses_semver_tags_and_ignores_prereleases() {
        assert_eq!(parse_semver_tag("v0.3.12"), Some(SemVer::new(0, 3, 12)));
        assert_eq!(parse_semver_tag("V1.2.3"), Some(SemVer::new(1, 2, 3)));
        assert_eq!(parse_semver_tag("2.0.0"), Some(SemVer::new(2, 0, 0)));
        assert_eq!(parse_semver_tag("v1.0.0-rc.1"), None);
        assert_eq!(parse_semver_tag("nightly"), None);
    }

    #[test]
    fn selects_default_ref_explicit_ref_latest_tag_and_reports_missing_ref() {
        let mut listing = RemoteRefListing {
            default_branch: Some("main".to_string()),
            head_sha: Some("3333333333333333333333333333333333333333".to_string()),
            ..Default::default()
        };
        listing.branches.insert(
            "main".to_string(),
            "3333333333333333333333333333333333333333".to_string(),
        );
        listing.branches.insert(
            "dev".to_string(),
            "4444444444444444444444444444444444444444".to_string(),
        );
        listing.tags.insert(
            "v0.2.0".to_string(),
            "2222222222222222222222222222222222222222".to_string(),
        );
        listing.tags.insert(
            "v0.10.0".to_string(),
            "3333333333333333333333333333333333333333".to_string(),
        );
        listing.tags.insert(
            "v0.11.0-alpha.1".to_string(),
            "5555555555555555555555555555555555555555".to_string(),
        );

        let def = select_remote_target(&listing, None, false).unwrap();
        assert_eq!(def.ref_name, "main");
        assert_eq!(def.matching_tag.as_deref(), Some("v0.10.0"));
        assert_eq!(def.latest_tag.as_deref(), Some("v0.10.0"));

        let latest = select_remote_target(&listing, None, true).unwrap();
        assert_eq!(latest.ref_name, "v0.10.0");
        assert_eq!(
            latest.commit_sha,
            "3333333333333333333333333333333333333333"
        );

        let dev = select_remote_target(&listing, Some("refs/heads/dev"), false).unwrap();
        assert_eq!(dev.ref_name, "dev");
        assert_eq!(dev.matching_tag, None);

        let missing = select_remote_target(&listing, Some("nope"), false).unwrap_err();
        let msg = missing.to_string();
        assert!(msg.contains("nope"));
        assert!(msg.contains("main"));
        assert!(msg.contains("v0.10.0"));
    }

    #[test]
    fn parses_version_and_sha_and_matches_prefixes() {
        let (ver, sha) = parse_version_and_sha("harness-sync 0.2.1 (ABCDEF1)\n");
        assert_eq!(ver.as_deref(), Some("0.2.1"));
        assert_eq!(sha.as_deref(), Some("abcdef1"));

        let (ver2, sha2) = parse_version_and_sha("harness-sync 0.1.0");
        assert_eq!(ver2.as_deref(), Some("0.1.0"));
        assert_eq!(sha2, None);

        let (ver3, sha3) = parse_version_and_sha("harness-sync 0.1.0 (dev) (5b7ad0e12345)");
        assert_eq!(ver3.as_deref(), Some("0.1.0"));
        assert_eq!(sha3.as_deref(), Some("5b7ad0e12345"));

        assert!(sha_matches(
            "5b7ad0e",
            "5b7ad0e5075e1b2e1435b64f449bacafd1a34376"
        ));
        assert!(!sha_matches(
            "5b7ad0",
            "5b7ad0e5075e1b2e1435b64f449bacafd1a34376"
        ));
        assert!(!sha_matches(
            "deadbee",
            "5b7ad0e5075e1b2e1435b64f449bacafd1a34376"
        ));
    }

    #[test]
    fn detects_cargo_target_paths_and_resolves_install_path() {
        assert!(is_cargo_target_binary(Path::new(
            "/work/repo/target/debug/harness-sync"
        )));
        assert!(is_cargo_target_binary(Path::new(
            "/work/repo/target/release/harness-sync"
        )));
        assert!(is_cargo_target_binary(Path::new(
            "/work/repo/target/aarch64-apple-darwin/release/harness-sync"
        )));
        assert!(!is_cargo_target_binary(Path::new(
            "/Users/dev/.local/bin/harness-sync"
        )));
        assert!(!is_cargo_target_binary(Path::new(
            "/Users/dev/.cargo/bin/harness-sync"
        )));

        let explicit = resolve_install_path(
            Some(Path::new("/tmp/custom-bin")),
            Some(Path::new("/work/repo/target/debug/harness-sync")),
            Some(Path::new("/Users/dev")),
            None,
        )
        .unwrap();
        assert_eq!(
            explicit.0,
            PathBuf::from("/tmp/custom-bin").join(BINARY_FILE_NAME)
        );
        assert!(explicit.1.is_none());

        let self_exe = resolve_install_path(
            None,
            Some(Path::new("/opt/bin/harness-sync")),
            Some(Path::new("/Users/dev")),
            None,
        )
        .unwrap();
        assert_eq!(self_exe.0, PathBuf::from("/opt/bin/harness-sync"));
        assert!(self_exe.1.is_none());

        let path_with_local = env::join_paths([Path::new("/Users/dev/.local/bin")]).unwrap();
        let cargo_dev = resolve_install_path(
            None,
            Some(Path::new("/work/repo/target/debug/harness-sync")),
            Some(Path::new("/Users/dev")),
            Some(&path_with_local),
        )
        .unwrap();
        assert_eq!(
            cargo_dev.0,
            PathBuf::from("/Users/dev/.local/bin").join(BINARY_FILE_NAME)
        );
        assert!(cargo_dev.1.is_some());

        let cargo_fallback = resolve_install_path(
            None,
            Some(Path::new("/work/repo/target/debug/harness-sync")),
            Some(Path::new("/Users/dev")),
            None,
        )
        .unwrap();
        assert_eq!(
            cargo_fallback.0,
            PathBuf::from("/Users/dev/.cargo/bin").join(BINARY_FILE_NAME)
        );
        assert!(cargo_fallback.1.is_some());
    }

    #[test]
    fn resolves_built_version_preferring_higher_semver_between_manifest_and_tag() {
        assert_eq!(
            resolve_built_version(Some("0.1.0"), Some("v1.0.0")).as_deref(),
            Some("1.0.0")
        );
        assert_eq!(
            resolve_built_version(Some("0.4.0"), None).as_deref(),
            Some("0.4.0")
        );
        assert_eq!(
            resolve_built_version(Some("1.2.0"), Some("v1.1.0")).as_deref(),
            Some("1.2.0")
        );
        assert_eq!(
            resolve_built_version(None, Some("v1.1.1")).as_deref(),
            Some("1.1.1")
        );
        assert_eq!(resolve_built_version(None, None), None);
    }
}
