//! The folder comparison service (module 8's backend): a full walk of both trees (no
//! Quick Open pruning — a comparison must see `node_modules` and `target` too), sizes
//! compared first, equal sizes hashed before two files are called the same.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use serde::Serialize;

use sha1::{Digest, Sha1};

use crate::scan::filter_paths;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirDiffEntry {
    pub path: String,
    /// `leftOnly`, `rightOnly`, `different`, `same`.
    pub status: String,
    pub left_size: u64,
    pub right_size: u64,
}

/// A parallel file walk without Quick Open's pruning: a folder comparison must see
/// `node_modules` and `target` too. Only `.git` is skipped.
fn walk_all_files(root: &str) -> HashMap<String, u64> {
    let root_path = PathBuf::from(root);
    let collected = std::sync::Mutex::new(Vec::<(String, u64)>::new());

    fn walk_dir<'a>(
        scope: &rayon::Scope<'a>,
        root_path: &'a Path,
        dir: PathBuf,
        shared: &'a std::sync::Mutex<Vec<(String, u64)>>,
    ) {
        let Ok(entries) = fs::read_dir(&dir) else {
            return;
        };
        let mut local = Vec::new();
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if entry.file_name().to_str() != Some(".git") {
                    subdirs.push(entry.path());
                }
            } else if kind.is_file() {
                let full = entry.path();
                if let Ok(relative) = full.strip_prefix(root_path) {
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    local.push((relative.to_string_lossy().replace('\\', "/"), size));
                }
            }
        }
        if !local.is_empty() {
            shared.lock().unwrap().append(&mut local);
        }
        for sub in subdirs {
            scope.spawn(move |s| walk_dir(s, root_path, sub, shared));
        }
    }

    rayon::scope(|s| {
        walk_dir(s, &root_path, root_path.clone(), &collected);
    });

    collected.into_inner().unwrap().into_iter().collect()
}

/// Streaming SHA-1 hash with a 64 KiB buffer so comparing large binaries never buffers
/// entire multi-hundred-MB files in RAM.
fn file_hash(path: &Path) -> Option<[u8; 20]> {
    let mut file = fs::File::open(path).ok()?;
    let mut hasher = Sha1::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(hasher.finalize().into())
}

/// Compare two folders file by file in parallel. Equal sizes hash to equal content before
/// two files are called the same. Directories themselves are not reported - only files,
/// with their status.
pub fn compare_roots(
    left: &str,
    right: &str,
    include: &str,
    exclude: &str,
) -> Result<Vec<DirDiffEntry>, String> {
    for (label, dir) in [("left", left), ("right", right)] {
        if !Path::new(dir).is_dir() {
            return Err(format!("The {label} folder does not exist: {dir}"));
        }
    }
    let (left_files, right_files) = rayon::join(|| walk_all_files(left), || walk_all_files(right));
    let mut paths: Vec<String> = Vec::with_capacity(left_files.len() + right_files.len());
    paths.extend(left_files.keys().cloned());
    paths.extend(right_files.keys().cloned());
    paths.par_sort_unstable();
    paths.dedup();
    let filtered = filter_paths(paths, include, exclude);
    let left_root = Path::new(left);
    let right_root = Path::new(right);
    let entries: Vec<DirDiffEntry> = filtered
        .into_par_iter()
        .filter_map(|path| {
            let (l_size, r_size) = (
                left_files.get(&path).copied(),
                right_files.get(&path).copied(),
            );
            let status = match (l_size, r_size) {
                (Some(_), None) => "leftOnly",
                (None, Some(_)) => "rightOnly",
                (Some(l), Some(r)) => {
                    if l != r {
                        "different"
                    } else if l == 0 {
                        "same"
                    } else {
                        let lp = left_root.join(&path);
                        let rp = right_root.join(&path);
                        let same = match (file_hash(&lp), file_hash(&rp)) {
                            (Some(a), Some(b)) => a == b,
                            _ => false,
                        };
                        if same {
                            "same"
                        } else {
                            "different"
                        }
                    }
                }
                (None, None) => return None,
            };
            Some(DirDiffEntry {
                path,
                status: status.to_owned(),
                left_size: l_size.unwrap_or(0),
                right_size: r_size.unwrap_or(0),
            })
        })
        .collect();
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_dirs_reports_statuses() {
        let left = tempfile::tempdir().unwrap();
        let right = tempfile::tempdir().unwrap();
        std::fs::write(left.path().join("same.txt"), b"x").unwrap();
        std::fs::write(right.path().join("same.txt"), b"x").unwrap();
        std::fs::write(left.path().join("diff.txt"), b"1").unwrap();
        std::fs::write(right.path().join("diff.txt"), b"2").unwrap();
        std::fs::write(left.path().join("only-l.txt"), b"").unwrap();
        std::fs::write(right.path().join("only-r.txt"), b"").unwrap();

        let mut entries = compare_roots(
            &left.path().display().to_string(),
            &right.path().display().to_string(),
            "",
            "",
        )
        .unwrap();
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        let by_path: std::collections::BTreeMap<&str, &str> = entries
            .iter()
            .map(|e| (e.path.as_str(), e.status.as_str()))
            .collect();
        assert_eq!(by_path["same.txt"], "same");
        assert_eq!(by_path["diff.txt"], "different");
        assert_eq!(by_path["only-l.txt"], "leftOnly");
        assert_eq!(by_path["only-r.txt"], "rightOnly");
    }
}
