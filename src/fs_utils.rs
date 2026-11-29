use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::error::SyncError;

/// Write bytes to `path` atomically using a temporary file in the same directory + rename.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), SyncError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| SyncError::io(parent, e))?;
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = NamedTempFile::new_in(parent).map_err(|e| SyncError::io(parent, e))?;
    tmp.write_all(bytes).map_err(|e| SyncError::io(path, e))?;
    tmp.flush().map_err(|e| SyncError::io(path, e))?;
    tmp.persist(path)
        .map_err(|e| SyncError::io(path, e.error))?;
    Ok(())
}

/// Compute lowercase hex SHA-256 of a byte slice.
pub fn hash_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// Check if a file/directory entry name should be skipped during recursive copy/hashing.
pub fn should_skip_bundle_entry(name: &str) -> bool {
    name == ".git" || name == ".DS_Store"
}

/// Compute a deterministic SHA-256 digest of a directory tree (optionally overriding the bytes of
/// one relative file path, e.g., `SKILL.md` after frontmatter transformation).
pub fn hash_directory_with_override(
    dir: &Path,
    override_rel_path: Option<(&str, &[u8])>,
) -> Result<String, SyncError> {
    let mut entries: BTreeMap<String, (Vec<u8>, bool)> = BTreeMap::new();
    let mut visited_dirs = HashSet::new();
    collect_files_for_hash(dir, dir, override_rel_path, &mut visited_dirs, &mut entries)?;

    let mut hasher = Sha256::new();
    for (rel, (data, is_exec)) in entries {
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(if is_exec { b"1" } else { b"0" });
        hasher.update(b"\0");
        hasher.update((data.len() as u64).to_le_bytes());
        hasher.update(&data);
        hasher.update(b"\0");
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn collect_files_for_hash(
    root: &Path,
    current: &Path,
    override_rel_path: Option<(&str, &[u8])>,
    visited_dirs: &mut HashSet<PathBuf>,
    out: &mut BTreeMap<String, (Vec<u8>, bool)>,
) -> Result<(), SyncError> {
    let canon = fs::canonicalize(current).map_err(|e| SyncError::io(current, e))?;
    if !visited_dirs.insert(canon.clone()) {
        // Cycle detected; skip
        return Ok(());
    }

    let read_dir = fs::read_dir(current).map_err(|e| SyncError::io(current, e))?;
    let mut children: Vec<PathBuf> = Vec::new();
    for entry in read_dir {
        let entry = entry.map_err(|e| SyncError::io(current, e))?;
        children.push(entry.path());
    }
    children.sort();

    for path in children {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if should_skip_bundle_entry(name) {
            continue;
        }
        // Follow symlinks via fs::metadata; skip broken symlinks safely
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            collect_files_for_hash(root, &path, override_rel_path, visited_dirs, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let is_exec = is_executable(&meta);
            let data = match override_rel_path {
                Some((ov_rel, ov_bytes)) if ov_rel == rel => ov_bytes.to_vec(),
                _ => fs::read(&path).map_err(|e| SyncError::io(&path, e))?,
            };
            out.insert(rel, (data, is_exec));
        }
    }

    visited_dirs.remove(&canon);
    Ok(())
}

/// Recursively copy `src` directory into `dst`, following symlinks safely (cycle-guarded),
/// skipping `.git` and `.DS_Store`, preserving executable permission bits on Unix, and optionally
/// overriding the bytes written for a specific relative file (e.g., transformed `SKILL.md`).
pub fn copy_dir_recursive_with_override(
    src: &Path,
    dst: &Path,
    override_rel_path: Option<(&str, &[u8])>,
    warnings: &mut Vec<String>,
) -> Result<(), SyncError> {
    let mut visited_dirs = HashSet::new();
    copy_dir_inner(
        src,
        src,
        dst,
        override_rel_path,
        &mut visited_dirs,
        warnings,
    )
}

fn copy_dir_inner(
    root_src: &Path,
    current_src: &Path,
    current_dst: &Path,
    override_rel_path: Option<(&str, &[u8])>,
    visited_dirs: &mut HashSet<PathBuf>,
    warnings: &mut Vec<String>,
) -> Result<(), SyncError> {
    let canon = fs::canonicalize(current_src).map_err(|e| SyncError::io(current_src, e))?;
    if !visited_dirs.insert(canon.clone()) {
        warnings.push(format!(
            "Skipped symlink cycle at {}",
            current_src.display()
        ));
        return Ok(());
    }

    fs::create_dir_all(current_dst).map_err(|e| SyncError::io(current_dst, e))?;

    let read_dir = fs::read_dir(current_src).map_err(|e| SyncError::io(current_src, e))?;
    let mut children: Vec<PathBuf> = Vec::new();
    for entry in read_dir {
        let entry = entry.map_err(|e| SyncError::io(current_src, e))?;
        children.push(entry.path());
    }
    children.sort();

    for path in children {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if should_skip_bundle_entry(name) {
            continue;
        }
        let meta = match fs::metadata(&path) {
            Ok(m) => m,
            Err(_) => {
                warnings.push(format!("Skipped broken symlink at {}", path.display()));
                continue;
            }
        };
        let target = current_dst.join(name);
        if meta.is_dir() {
            copy_dir_inner(
                root_src,
                &path,
                &target,
                override_rel_path,
                visited_dirs,
                warnings,
            )?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root_src)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = match override_rel_path {
                Some((ov_rel, ov_bytes)) if ov_rel == rel => ov_bytes.to_vec(),
                _ => fs::read(&path).map_err(|e| SyncError::io(&path, e))?,
            };
            atomic_write(&target, &bytes)?;
            copy_permissions(&meta, &target)?;
        }
    }

    visited_dirs.remove(&canon);
    Ok(())
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
fn copy_permissions(src_meta: &fs::Metadata, dst: &Path) -> Result<(), SyncError> {
    use std::os::unix::fs::PermissionsExt;
    let mode = src_meta.permissions().mode();
    if mode & 0o111 != 0 {
        let mut perms = fs::metadata(dst)
            .map_err(|e| SyncError::io(dst, e))?
            .permissions();
        perms.set_mode(perms.mode() | (mode & 0o755));
        fs::set_permissions(dst, perms).map_err(|e| SyncError::io(dst, e))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn copy_permissions(_src_meta: &fs::Metadata, _dst: &Path) -> Result<(), SyncError> {
    Ok(())
}

/// Check whether two paths refer to the same directory/file (handling symlinks if both exist,
/// or normalized path comparison if either does not yet exist).
pub fn is_same_path(a: &Path, b: &Path) -> bool {
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b)) {
        return ca == cb;
    }
    let na = a
        .to_string_lossy()
        .trim_end_matches(['/', '\\'])
        .to_string();
    let nb = b
        .to_string_lossy()
        .trim_end_matches(['/', '\\'])
        .to_string();
    na == nb
}

/// Lightweight check whether a project-relative path (such as `.agents/mcp_config.json`) appears
/// to be gitignored via `.gitignore` or `.git/info/exclude`.
pub fn is_probably_gitignored(project_root: &Path, rel_path: &str) -> bool {
    let candidates = [
        project_root.join(".gitignore"),
        project_root.join(".git").join("info").join("exclude"),
    ];
    let norm_rel = rel_path.trim_start_matches("./").trim_start_matches('/');
    let parent_dir = Path::new(norm_rel)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();

    for file in candidates {
        let Ok(contents) = fs::read_to_string(&file) else {
            continue;
        };
        for line in contents.lines() {
            let pat = line.trim();
            if pat.is_empty() || pat.starts_with('#') || pat.starts_with('!') {
                continue;
            }
            let pat_clean = pat.trim_start_matches('/').trim_end_matches('/');
            if pat_clean == norm_rel || (!parent_dir.is_empty() && pat_clean == parent_dir) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn atomic_write_creates_parents_and_replaces_file() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("a/b/test.txt");
        atomic_write(&file, b"v1").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "v1");
        atomic_write(&file, b"v2").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "v2");
    }

    #[test]
    fn copy_dir_preserves_exec_bit_and_skips_ds_store() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        fs::create_dir_all(src.join("scripts")).unwrap();
        fs::write(src.join("SKILL.md"), "raw").unwrap();
        fs::write(src.join(".DS_Store"), "junk").unwrap();
        let script = src.join("scripts/run.sh");
        fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let mut warnings = Vec::new();
        copy_dir_recursive_with_override(
            &src,
            &dst,
            Some(("SKILL.md", b"transformed")),
            &mut warnings,
        )
        .unwrap();

        assert!(warnings.is_empty());
        assert_eq!(
            fs::read_to_string(dst.join("SKILL.md")).unwrap(),
            "transformed"
        );
        assert!(!dst.join(".DS_Store").exists());
        assert!(dst.join("scripts/run.sh").exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dst.join("scripts/run.sh"))
                .unwrap()
                .permissions()
                .mode();
            assert_ne!(mode & 0o111, 0, "executable bit should be preserved");
        }
    }

    #[cfg(unix)]
    #[test]
    fn copy_dir_handles_symlink_cycle_and_broken_symlink() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("SKILL.md"), "ok").unwrap();
        symlink(&src, src.join("loop")).unwrap();
        symlink(tmp.path().join("nonexistent"), src.join("broken")).unwrap();

        let mut warnings = Vec::new();
        copy_dir_recursive_with_override(&src, &dst, None, &mut warnings).unwrap();
        assert!(dst.join("SKILL.md").exists());
        assert!(warnings.iter().any(|w| w.contains("symlink cycle")));
        assert!(warnings.iter().any(|w| w.contains("broken symlink")));
    }

    #[test]
    fn gitignore_detection_works() {
        let tmp = TempDir::new().unwrap();
        assert!(!is_probably_gitignored(
            tmp.path(),
            ".agents/mcp_config.json"
        ));
        fs::write(tmp.path().join(".gitignore"), ".agents/\n").unwrap();
        assert!(is_probably_gitignored(
            tmp.path(),
            ".agents/mcp_config.json"
        ));
    }
}
