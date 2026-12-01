use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn git_stdout(manifest_dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(manifest_dir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn emit_git_rerun_if_exists(manifest_dir: &Path, git_rel_path: &str) -> Option<PathBuf> {
    let raw = git_stdout(manifest_dir, &["rev-parse", "--git-path", git_rel_path])?;
    let p = PathBuf::from(&raw);
    let resolved = if p.is_absolute() {
        p
    } else {
        manifest_dir.join(p)
    };
    if resolved.exists() {
        println!("cargo:rerun-if-changed={}", resolved.display());
        Some(resolved)
    } else {
        None
    }
}

fn main() {
    let pkg_version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
    let manifest_dir = env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    let sha = git_stdout(&manifest_dir, &["rev-parse", "HEAD"])
        .filter(|s| s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit()))
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let short_sha = if sha.len() >= 7 {
        sha[..7].to_string()
    } else {
        String::new()
    };

    let version_string = if short_sha.is_empty() {
        pkg_version
    } else {
        format!("{pkg_version} ({short_sha})")
    };

    println!("cargo:rustc-env=HARNESS_SYNC_GIT_SHA={sha}");
    println!("cargo:rustc-env=HARNESS_SYNC_GIT_SHORT_SHA={short_sha}");
    println!("cargo:rustc-env=HARNESS_SYNC_VERSION_STRING={version_string}");

    if let Some(head_path) = emit_git_rerun_if_exists(&manifest_dir, "HEAD") {
        let _ = emit_git_rerun_if_exists(&manifest_dir, "packed-refs");
        if let Ok(head_contents) = fs::read_to_string(&head_path) {
            if let Some(ref_target) = head_contents.trim().strip_prefix("ref:") {
                let ref_target = ref_target.trim();
                if !ref_target.is_empty() {
                    let _ = emit_git_rerun_if_exists(&manifest_dir, ref_target);
                }
            }
        }
    }
}
