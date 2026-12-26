//! ggs-git::revision — a file's bytes/text at any revision, the temp-blob handoff the
//! diff editors read, and the repository head's parsed shape (branch, ahead/behind) the
//! Source Control view shows.

use std::fs;
use std::path::Path;

use serde::Serialize;

use crate::runner::Git;

static TEMP_BLOB_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A file's raw bytes at one revision, over the git CLI: `git cat-file` of `<rev>:<path>`,
/// where `:index` (the staged copy) reads the index's stage-0 entry. `Ok(None)` when the path
/// does not exist at that revision (the missing side of an added or deleted file); binary
/// content passes through undecoded. `pub(crate)`: the extension pages' byte services
/// (`cmd_ext`'s `ext_page_revision_bytes`) read revision sides through it too.
pub fn revision_file_bytes(
    git: &Git,
    revision: &str,
    path: &str,
) -> Result<Option<Vec<u8>>, String> {
    let spec = format!(
        "{}:{path}",
        if revision == ":index" { "" } else { revision }
    );
    // Single subprocess instead of `cat-file -e` followed by `cat-file blob`: a missing
    // path/object exits non-zero (treated as None), while a spawn failure still errors.
    let output = git.raw_output(&["cat-file", "blob", &spec])?;
    if !output.status.success() {
        return Ok(None);
    }
    Ok(Some(output.stdout))
}

/// What sits at `<revision>:<path>`: nothing, a regular blob, or a gitlink submodule
/// rendered as VS Code / git's standard `Subproject commit <oid>\n` text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevisionContent {
    Missing,
    Blob(Vec<u8>),
    Submodule(String),
}

/// Read a path at `revision` (or `:index`), falling back to gitlink mode `160000`
/// lookup when `cat-file blob` does not find a blob.
pub fn revision_entry(
    git: &Git,
    revision: &str,
    path: &str,
) -> Result<RevisionContent, String> {
    if let Some(bytes) = revision_file_bytes(git, revision, path)? {
        return Ok(RevisionContent::Blob(bytes));
    }
    if revision == ":index" {
        if let Ok(out) = git.output(&["ls-files", "--stage", "--", path]) {
            let mut fallback: Option<String> = None;
            for line in out.lines() {
                let Some((meta, _)) = line.split_once('\t') else {
                    continue;
                };
                let parts: Vec<&str> = meta.split_whitespace().collect();
                if parts.len() >= 3 && parts[0] == "160000" {
                    let text = format!("Subproject commit {}\n", parts[1]);
                    if parts[2] == "0" {
                        return Ok(RevisionContent::Submodule(text));
                    }
                    if fallback.is_none() {
                        fallback = Some(text);
                    }
                }
            }
            if let Some(text) = fallback {
                return Ok(RevisionContent::Submodule(text));
            }
        }
    } else if !revision.is_empty() {
        if let Ok(out) = git.output(&["ls-tree", revision, "--", path]) {
            for line in out.lines() {
                let Some((meta, _)) = line.split_once('\t') else {
                    continue;
                };
                let parts: Vec<&str> = meta.split_whitespace().collect();
                if parts.len() >= 3 && parts[0] == "160000" {
                    return Ok(RevisionContent::Submodule(format!(
                        "Subproject commit {}\n",
                        parts[2]
                    )));
                }
            }
        }
    }
    Ok(RevisionContent::Missing)
}

fn is_gitlink_in_repo(repo_path: &str, rel_path: &str) -> bool {
    let git = Git::new(repo_path);
    if let Ok(out) = git.output(&["ls-files", "--stage", "--", rel_path]) {
        if out
            .lines()
            .any(|line| line.starts_with("160000 "))
        {
            return true;
        }
    }
    if let Ok(out) = git.output(&["ls-tree", "HEAD", "--", rel_path]) {
        if out
            .lines()
            .any(|line| line.starts_with("160000 "))
        {
            return true;
        }
    }
    false
}

/// Resolve a working-tree directory that represents a submodule (gitlink) into git's
/// standard `Subproject commit <oid>[-dirty]\n` representation. Returns `Ok(None)` when
/// the path is not a directory or not a submodule.
pub fn working_submodule_text(repo_path: &str, rel_path: &str) -> Result<Option<String>, String> {
    let full = Path::new(repo_path).join(rel_path);
    if !full.is_dir() {
        return Ok(None);
    }
    let has_git = full.join(".git").exists();
    if !has_git && !is_gitlink_in_repo(repo_path, rel_path) {
        return Ok(None);
    }
    if !has_git {
        return Ok(Some("Subproject commit (uninitialized)\n".to_owned()));
    }
    let sub_git = Git::new(&full);
    let oid = sub_git
        .output(&["rev-parse", "HEAD"])
        .map(|s| s.trim().to_owned())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "(unborn)".to_owned());
    let dirty = sub_git
        .output(&["status", "--porcelain"])
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    Ok(Some(format!(
        "Subproject commit {oid}{}\n",
        if dirty { "-dirty" } else { "" }
    )))
}

/// Write `bytes` to a fresh temp file named after `path`'s basename, in a directory unique to
/// this call, and return its absolute path.
pub fn write_temp_blob(path: &str, bytes: &[u8]) -> Result<String, String> {
    let seq = TEMP_BLOB_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("git-graph-studio-hex-{}-{seq}", std::process::id()));
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let name = Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let target = dir.join(name);
    fs::write(&target, bytes).map_err(|e| format!("{}: {e}", target.display()))?;
    Ok(target.display().to_string())
}

/// The status bar's left items: the repository's folder name, the checked-out branch (or
/// the short hash when detached), plus how far it is ahead of / behind its upstream.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadInfo {
    pub repo: String,
    pub branch: Option<String>,
    pub short_hash: String,
    /// The full commit hash — the unambiguous form every write naming HEAD takes
    /// (a 7-character prefix is ambiguous in a large repository).
    pub hash: String,
    pub ahead: u32,
    pub behind: u32,
    pub upstream: Option<String>,
}

/// The repository's folder name, as the status bar's repo item shows it. A path without a
/// final component (a root) yields the empty string, which the frontend reads as "no item".
pub fn repo_folder_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

/// The `# branch.*` header lines of `git status --porcelain=v2 --branch`, as `HeadInfo`.
/// A detached HEAD reports `branch.head (detached)`, an empty repo `branch.oid (initial)`.
pub fn parse_status_branch(out: &str) -> HeadInfo {
    let mut info = HeadInfo {
        repo: String::new(),
        branch: None,
        short_hash: String::new(),
        hash: String::new(),
        ahead: 0,
        behind: 0,
        upstream: None,
    };
    for line in out.lines() {
        let Some(rest) = line.strip_prefix("# branch.") else {
            continue;
        };
        if let Some(head) = rest.strip_prefix("head ") {
            if head != "(detached)" {
                info.branch = Some(head.to_owned());
            }
        } else if let Some(oid) = rest.strip_prefix("oid ") {
            if oid != "(initial)" {
                // `rev-parse --short` yields 7+ characters; 7 matches every hash the app shows.
                info.short_hash = oid.chars().take(7).collect();
                info.hash = oid.to_owned();
            }
        } else if let Some(upstream) = rest.strip_prefix("upstream ") {
            info.upstream = Some(upstream.to_owned());
        } else if let Some(ab) = rest.strip_prefix("ab ") {
            let mut counts = ab.split_whitespace();
            info.ahead = counts
                .next()
                .and_then(|c| c.trim_start_matches('+').parse().ok())
                .unwrap_or(0);
            info.behind = counts
                .next()
                .and_then(|c| c.trim_start_matches('-').parse().ok())
                .unwrap_or(0);
        }
    }
    info
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_status_branch_reports_the_short_and_the_full_hash() {
        let out = "# branch.oid 3b8b1f9e5b6cf01a03a3bf9b3f79be4b2c5c80d5\n\
                   # branch.head main\n\
                   # branch.upstream origin/main\n\
                   # branch.ab +2 -1\n";
        let info = parse_status_branch(out);
        assert_eq!(info.short_hash, "3b8b1f9");
        assert_eq!(info.hash, "3b8b1f9e5b6cf01a03a3bf9b3f79be4b2c5c80d5");
        assert_eq!(info.branch.as_deref(), Some("main"));
        assert_eq!(info.upstream.as_deref(), Some("origin/main"));
        assert_eq!(info.ahead, 2);
        assert_eq!(info.behind, 1);

        // Detached HEAD and the unborn branch keep the empty hash pair.
        let detached = parse_status_branch(
            "# branch.oid deadbeef00000000\n# branch.head (detached)\n",
        );
        assert_eq!(detached.branch, None);
        assert_eq!(detached.short_hash, "deadbee");
        assert_eq!(detached.hash, "deadbeef00000000");
        let unborn = parse_status_branch("# branch.oid (initial)\n# branch.head main\n");
        assert_eq!(unborn.short_hash, "");
        assert_eq!(unborn.hash, "");
    }

    #[test]
    fn revision_entry_and_working_submodule_text_resolve_gitlinks() {
        use crate::testkit_ext::{commit, write, ScratchGit};
        use ggs_testkit::Scratch;

        let scratch = Scratch::new("rev-submodule");
        let sub_src = scratch.repo("subsrc");
        let oid1 = commit(&sub_src, "a.txt", "v1\n", "sub v1");
        let main = scratch.repo("main");
        main.run(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            &sub_src.repo.display().to_string(),
            "deps/sub",
        ])
        .unwrap();
        main.run(&["commit", "-q", "-m", "add sub"]).unwrap();

        let expected = format!("Subproject commit {oid1}\n");
        assert_eq!(
            revision_entry(&main, "HEAD", "deps/sub").unwrap(),
            RevisionContent::Submodule(expected.clone())
        );
        assert_eq!(
            revision_entry(&main, ":index", "deps/sub").unwrap(),
            RevisionContent::Submodule(expected.clone())
        );
        assert_eq!(
            working_submodule_text(&main.repo.display().to_string(), "deps/sub").unwrap(),
            Some(expected)
        );

        let sub_work = Git::new(main.repo.join("deps/sub"));
        write(&sub_work, "a.txt", "dirty\n");
        assert_eq!(
            working_submodule_text(&main.repo.display().to_string(), "deps/sub").unwrap(),
            Some(format!("Subproject commit {oid1}-dirty\n"))
        );
    }
}
