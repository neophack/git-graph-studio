//! The Source Control view: status listing and mutations alike through the git CLI.
//!
//! The status read parses `git status --porcelain` directly (one spawn per refresh — the
//! watcher's debounced batches pace it, the same way VS Code's own Git extension works); the
//! write path runs `git` deliberately — reproducing staging/commit/merge through anything else
//! would mean reimplementing what git already does well.

use std::path::Path;

use ggs_base::workspace::WorkspaceRoots;
use ggs_git::diff::{self, DiffOptions, LineDiff};
use ggs_git::ops;
use ggs_git::revision::{revision_entry, working_submodule_text, RevisionContent};
use ggs_git::runner::{has_undecodable_name, run_chunked, run_pathspec_stdin, Git};
use serde::Deserialize;
use tauri::State;

/// The repository a command acts on: the one the view names (`repo`, a submodule's section
/// of the view), or the open repository when it names none. See `WorkspaceRoots::resolve_repo`.
fn open_repo(roots: &State<WorkspaceRoots>, repo: Option<String>) -> Result<String, String> {
    roots.resolve_repo(repo)
}

/// The working tree's changes, staged and unstaged halves kept apart, as the two sections of
/// the Source Control view list them.
#[tauri::command]
pub async fn scm_status(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<Vec<ops::ScmStatusChange>, String> {
    let git = git(&roots, repo)?;
    tauri::async_runtime::spawn_blocking(move || ops::status(&git))
        .await
        .map_err(|e| e.to_string())?
}

/// A file's commits, newest first, following the path across renames — the Timeline view's
/// listing.
#[tauri::command]
pub async fn file_log(
    roots: State<'_, WorkspaceRoots>,
    path: String,
    limit: Option<usize>,
    repo: Option<String>,
) -> Result<Vec<ops::FileLogEntry>, String> {
    let git = git(&roots, repo)?;
    tauri::async_runtime::spawn_blocking(move || {
        ops::file_log(&git, &path, limit.unwrap_or(300).clamp(1, 1000))
    })
    .await
    .map_err(|e| e.to_string())?
}

/* ---------- The diff editors' line diff (gix-computed, never the frontend) ---------- */

/// One side of a `scm_diff`: where its text comes from. `revision` carries the
/// `read_file_at` vocabulary — `*` the working tree, `:index` the staged copy, anything
/// else a git revision — and `text` overrides the read entirely (the diff editor's live
/// buffer, so edits re-diff without touching the disk).
#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DiffSideSpec {
    pub revision: String,
    pub path: String,
    pub text: Option<String>,
}

/// A side's decoded text plus its binary verdict, resolved exactly like the diff editor's
/// own side reads do: an explicit text is used as it is, the working tree reads off disk,
/// a revision through the git runner. A path absent on its side is an empty text (the
/// deleted or not-yet-added half of a diff); only the working tree's read can fail for
/// reasons worth surfacing.
fn diff_side_text(side: &DiffSideSpec, repo_path: &str) -> Result<(String, bool), String> {
    if let Some(text) = &side.text {
        return Ok((text.clone(), false));
    }
    if side.revision == "*" {
        let rel = Path::new(&side.path);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(format!("{}: invalid repository-relative path", side.path));
        }
        let full = Path::new(repo_path).join(rel);
        let meta = match std::fs::metadata(&full) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((String::new(), false));
            }
            Err(error) => return Err(format!("{}: {error}", side.path)),
        };
        if meta.is_dir() {
            return match working_submodule_text(repo_path, &side.path)? {
                Some(text) => Ok((text, false)),
                None => Err(format!("{}: is a directory", side.path)),
            };
        }
        if let Ok(probe) = ggs_text::probe::probe(&full.display().to_string()) {
            if probe.binary {
                return Ok((String::new(), true));
            }
        }
        let bytes = match std::fs::read(&full) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((String::new(), false));
            }
            Err(error) => return Err(format!("{}: {error}", side.path)),
        };
        let contents = ggs_fs::decode(bytes, None);
        return Ok((contents.contents.unwrap_or_default(), contents.binary));
    }
    let git = Git::new(repo_path);
    match revision_entry(&git, &side.revision, &side.path)? {
        RevisionContent::Missing => Ok((String::new(), false)),
        RevisionContent::Submodule(text) => Ok((text, false)),
        RevisionContent::Blob(bytes) => {
            let contents = ggs_fs::decode(bytes, None);
            Ok((contents.contents.unwrap_or_default(), contents.binary))
        }
    }
}

/// The line diff the diff editors render, computed backend-side by the gix engine
/// (`ggs_git::diff`): git's own algorithm and slider heuristics, git's own hunk
/// numbering. Both sides resolve here — revision reads, working-tree reads or the
/// caller's live buffer — so the frontend never diffs, whatever the file's size.
#[tauri::command]
pub async fn scm_diff(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
    left: DiffSideSpec,
    right: DiffSideSpec,
    ignore_whitespace: Option<bool>,
    ignore_case: Option<bool>,
) -> Result<LineDiff, String> {
    // The repository matters only where a side reads one — two explicit texts (the
    // folder compare's pair, the diff editor's own resolved sides) diff without one.
    let needs_repo = left.text.is_none() || right.text.is_none();
    let repo_path = if needs_repo {
        open_repo(&roots, repo)?
    } else {
        open_repo(&roots, repo).unwrap_or_default()
    };
    let options = DiffOptions {
        ignore_whitespace: ignore_whitespace.unwrap_or(false),
        ignore_case: ignore_case.unwrap_or(false),
    };
    tauri::async_runtime::spawn_blocking(move || scm_diff_impl(&repo_path, &left, &right, options))
        .await
        .map_err(|e| e.to_string())?
}

fn scm_diff_impl(
    repo_path: &str,
    left: &DiffSideSpec,
    right: &DiffSideSpec,
    options: DiffOptions,
) -> Result<LineDiff, String> {
    let (old, left_binary) = diff_side_text(left, repo_path)?;
    let (new, right_binary) = diff_side_text(right, repo_path)?;
    if left_binary
        || right_binary
        || diff::looks_binary(old.as_bytes())
        || diff::looks_binary(new.as_bytes())
    {
        return Ok(LineDiff {
            binary: true,
            ..LineDiff::default()
        });
    }
    Ok(diff::text_diff(&old, &new, options))
}

/// One side of a single-shot `scm_open_diff`: repo-relative path plus git revision (`*` for
/// working tree, `:index` for staged, or any git commit/ref) and whether the side exists.
#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct OpenDiffSideSpec {
    pub revision: String,
    pub path: String,
    pub exists: bool,
}

#[derive(serde::Serialize, Debug)]
#[serde(rename_all = "camelCase")]
struct OpenDiffSideMeta {
    binary: bool,
    size: u64,
    encoding: String,
    eol: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    submodule: bool,
}

#[derive(serde::Serialize, Debug)]
#[serde(rename_all = "camelCase")]
struct OpenDiffHeader {
    left: OpenDiffSideMeta,
    right: OpenDiffSideMeta,
    left_len: usize,
    right_len: usize,
    diff: LineDiff,
}

fn empty_file_contents() -> ggs_fs::FileContents {
    ggs_fs::FileContents {
        contents: Some(String::new()),
        binary: false,
        size: 0,
        encoding: "utf8".to_owned(),
        eol: "lf".to_owned(),
    }
}

fn text_file_contents(text: String) -> ggs_fs::FileContents {
    ggs_fs::FileContents {
        size: text.len() as u64,
        contents: Some(text),
        binary: false,
        encoding: "utf8".to_owned(),
        eol: "lf".to_owned(),
    }
}

fn read_open_diff_side(
    side: &OpenDiffSideSpec,
    repo_path: &str,
) -> Result<(ggs_fs::FileContents, bool), String> {
    if !side.exists {
        return Ok((empty_file_contents(), false));
    }
    if side.revision == "*" {
        let rel = Path::new(&side.path);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(format!("{}: invalid repository-relative path", side.path));
        }
        let full = Path::new(repo_path).join(rel);
        let meta = match std::fs::metadata(&full) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((empty_file_contents(), false));
            }
            Err(error) => return Err(format!("{}: {error}", side.path)),
        };
        if meta.is_dir() {
            return match working_submodule_text(repo_path, &side.path)? {
                Some(text) => Ok((text_file_contents(text), true)),
                None => Err(format!("{}: is a directory", side.path)),
            };
        }
        // Sniff the first 8 KiB before reading a large binary file whole into RAM.
        if let Ok(probe) = ggs_text::probe::probe(&full.display().to_string()) {
            if probe.binary {
                return Ok((
                    ggs_fs::FileContents {
                        contents: None,
                        binary: true,
                        size: probe.size,
                        encoding: "utf8".to_owned(),
                        eol: "lf".to_owned(),
                    },
                    false,
                ));
            }
        }
        let bytes = match std::fs::read(&full) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(format!("{}: {error}", side.path)),
        };
        return Ok((ggs_fs::decode(bytes, None), false));
    }
    let git = Git::new(repo_path);
    match revision_entry(&git, &side.revision, &side.path)? {
        RevisionContent::Missing => Ok((empty_file_contents(), false)),
        RevisionContent::Submodule(text) => Ok((text_file_contents(text), true)),
        RevisionContent::Blob(bytes) => Ok((ggs_fs::decode(bytes, None), false)),
    }
}

pub(crate) fn scm_open_diff_impl(
    repo_path: &str,
    left: &OpenDiffSideSpec,
    right: &OpenDiffSideSpec,
    options: DiffOptions,
) -> Result<Vec<u8>, String> {
    // Read both sides concurrently: two git revision reads (or git + disk) run in parallel.
    let (left_res, right_res) = std::thread::scope(|scope| {
        let left_handle = scope.spawn(|| read_open_diff_side(left, repo_path));
        let right_res = read_open_diff_side(right, repo_path);
        let left_res = left_handle
            .join()
            .map_err(|_| "left side diff read panicked".to_owned())?;
        Ok::<_, String>((left_res, right_res))
    })?;
    let (left_file, left_submodule) = left_res?;
    let (right_file, right_submodule) = right_res?;

    let is_binary = left_file.binary || right_file.binary;
    let left_text = if is_binary {
        ""
    } else {
        left_file.contents.as_deref().unwrap_or("")
    };
    let right_text = if is_binary {
        ""
    } else {
        right_file.contents.as_deref().unwrap_or("")
    };
    let diff = if is_binary {
        LineDiff {
            binary: true,
            ..LineDiff::default()
        }
    } else {
        diff::text_diff(left_text, right_text, options)
    };

    let header = OpenDiffHeader {
        left: OpenDiffSideMeta {
            binary: left_file.binary,
            size: left_file.size,
            encoding: left_file.encoding,
            eol: left_file.eol,
            submodule: left_submodule,
        },
        right: OpenDiffSideMeta {
            binary: right_file.binary,
            size: right_file.size,
            encoding: right_file.encoding,
            eol: right_file.eol,
            submodule: right_submodule,
        },
        left_len: left_text.len(),
        right_len: right_text.len(),
        diff,
    };
    let header_bytes = serde_json::to_vec(&header).map_err(|e| e.to_string())?;
    let mut payload =
        Vec::with_capacity(8 + header_bytes.len() + left_text.len() + right_text.len());
    payload.extend_from_slice(&(header_bytes.len() as u64).to_le_bytes());
    payload.extend_from_slice(&header_bytes);
    payload.extend_from_slice(left_text.as_bytes());
    payload.extend_from_slice(right_text.as_bytes());
    Ok(payload)
}

/// Single-shot Git diff loader: reads both sides in parallel, computes the line/char diff
/// in Rust, and returns a raw binary IPC payload (8-byte LE header length + JSON header
/// with metadata and hunks + raw UTF-8 left bytes + raw UTF-8 right bytes). Eliminates
/// JSON escaping of full file bodies and the round-trip back to `scm_diff` on open.
#[tauri::command]
pub async fn scm_open_diff(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
    left: OpenDiffSideSpec,
    right: OpenDiffSideSpec,
    ignore_whitespace: Option<bool>,
    ignore_case: Option<bool>,
) -> Result<tauri::ipc::Response, String> {
    let repo_path = open_repo(&roots, repo)?;
    let options = DiffOptions {
        ignore_whitespace: ignore_whitespace.unwrap_or(false),
        ignore_case: ignore_case.unwrap_or(false),
    };
    let bytes = tauri::async_runtime::spawn_blocking(move || {
        scm_open_diff_impl(&repo_path, &left, &right, options)
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(tauri::ipc::Response::new(bytes))
}

/* ---------- The palette's mutations (branch/remote/stash/tag) ---------- */

/// Offload a blocking git CLI call onto Tokio's blocking pool so async IPC workers stay
/// free for concurrent status refreshes, diffs, and symbol queries.
async fn run_blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn scm_rename_branch(
    roots: State<'_, WorkspaceRoots>,
    old_name: String,
    new_name: String,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::rename_branch(&git, &old_name, &new_name)).await
}

#[tauri::command]
pub async fn scm_delete_branch(
    roots: State<'_, WorkspaceRoots>,
    branch_name: String,
    force: bool,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::delete_branch(&git, &branch_name, force)).await
}

#[tauri::command]
pub async fn scm_delete_remote_branch(
    roots: State<'_, WorkspaceRoots>,
    remote: String,
    branch: String,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::delete_remote_branch(&git, &remote, &branch)).await
}

#[tauri::command]
pub async fn scm_delete_remote_tag(
    roots: State<'_, WorkspaceRoots>,
    remote: String,
    tag_name: String,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::delete_remote_tag(&git, &remote, &tag_name)).await
}

#[tauri::command]
pub async fn scm_merge(
    roots: State<'_, WorkspaceRoots>,
    name: String,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::merge(&git, &name)).await
}

#[tauri::command]
pub async fn scm_rebase(
    roots: State<'_, WorkspaceRoots>,
    name: String,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::rebase(&git, &name)).await
}

/// Whether a stopped merge or rebase is pending — the fact the view's abort entries
/// word themselves by (and hide behind: the palette commands answer it before asking).
#[tauri::command]
pub async fn scm_operation_state(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<ops::OperationState, String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::operation_state(&git)).await
}

#[tauri::command]
pub async fn scm_abort_merge(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::abort_merge(&git)).await
}

#[tauri::command]
pub async fn scm_abort_rebase(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::abort_rebase(&git)).await
}

#[tauri::command]
pub async fn scm_add_remote(
    roots: State<'_, WorkspaceRoots>,
    name: String,
    url: String,
    fetch: bool,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::add_remote(&git, &name, &url, fetch)).await
}

#[tauri::command]
pub async fn scm_delete_remote(
    roots: State<'_, WorkspaceRoots>,
    name: String,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::delete_remote(&git, &name)).await
}

#[tauri::command]
pub async fn scm_push_stash(
    roots: State<'_, WorkspaceRoots>,
    message: String,
    include_untracked: bool,
    staged: bool,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::push_stash(&git, &message, include_untracked, staged)).await
}

#[tauri::command]
pub async fn scm_apply_stash(
    roots: State<'_, WorkspaceRoots>,
    selector: String,
    reinstate_index: bool,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::apply_stash(&git, &selector, reinstate_index)).await
}

#[tauri::command]
pub async fn scm_pop_stash(
    roots: State<'_, WorkspaceRoots>,
    selector: String,
    reinstate_index: bool,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::pop_stash(&git, &selector, reinstate_index)).await
}

#[tauri::command]
pub async fn scm_drop_stash(
    roots: State<'_, WorkspaceRoots>,
    selector: String,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::drop_stash(&git, &selector)).await
}

#[tauri::command]
pub async fn scm_add_tag(
    roots: State<'_, WorkspaceRoots>,
    tag_name: String,
    commit_hash: String,
    message: String,
    force: bool,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::add_tag(&git, &tag_name, &commit_hash, &message, force)).await
}

#[tauri::command]
pub async fn scm_delete_tag(
    roots: State<'_, WorkspaceRoots>,
    tag_name: String,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::delete_tag(&git, &tag_name)).await
}

/// The undone commit's message travels back, so the commit input can carry it.
#[tauri::command]
pub async fn scm_undo_last_commit(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<String, String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::undo_last_commit(&git)).await
}

fn git(roots: &State<WorkspaceRoots>, repo: Option<String>) -> Result<Git, String> {
    Ok(Git::new(open_repo(roots, repo)?))
}

/// Turn the open folder into a Git repository (`git init`), so the git-backed views — the
/// graph, the Source Control view, the branch in the status bar — come alive. The folder
/// itself is the repository's root; the caller re-opens it to re-resolve everything.
#[tauri::command]
pub async fn git_init(roots: State<'_, WorkspaceRoots>) -> Result<String, String> {
    let folder = open_repo(&roots, None)?;
    run_blocking(move || {
        Git::new(&folder).run(&["init"])?;
        Ok(folder)
    })
    .await
}

/// The batch writes' decode-replacement guard: git cannot address a file by the name it
/// reported when that name carries U+FFFD ([`ggs_git::runner::has_undecodable_name`] —
/// git's own lossy decode substituted it, so no pathspec matches the real file). The
/// write is refused with the path called out instead of failing in git with a "pathspec
/// did not match" that names nothing useful; the frontend raises the same refusal in the
/// user's language before the spawn, this one catching every other way in.
fn refuse_undecodable(action: &str, paths: &[String]) -> Result<(), String> {
    if let Some(path) = paths.iter().find(|p| has_undecodable_name(p)) {
        return Err(format!(
            "{action} refused: \"{path}\" — the name contains U+FFFD, git's replacement for bytes \
             it could not decode, so the file cannot be addressed by the reported name. Rename it, \
             or act on it from a terminal with its original name."
        ));
    }
    Ok(())
}

/// Stage the listed paths (`git add --all --`), in byte-bounded chunks — a selection of
/// hundreds of paths keeps every spawn's command line under Windows' 32 767-character
/// ceiling ([`ggs_git::runner::run_chunked`]; the runner's error-206 ladder cannot rescue
/// argument length).
pub(crate) fn stage_paths(git: &ggs_git::runner::Git, paths: &[String]) -> Result<(), String> {
    refuse_undecodable("Stage", paths)?;
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    run_pathspec_stdin(git, &["add"], &["add", "--all", "--"], &refs)
}

#[tauri::command]
pub async fn git_stage(
    roots: State<'_, WorkspaceRoots>,
    paths: Vec<String>,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || stage_paths(&git, &paths)).await
}

#[tauri::command]
pub async fn git_stage_all(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || git.run(&["add", "--all"])).await
}

/// Stage only the tracked files' changes ("Stage All Tracked Changes"): modifications and
/// deletions across the whole tree, never the untracked ones.
#[tauri::command]
pub async fn git_stage_all_tracked(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::stage_all_tracked(&git)).await
}

/// Stage only the untracked files ("Stage All Untracked Changes"); the tracked files'
/// changes stay unstaged.
#[tauri::command]
pub async fn git_stage_all_untracked(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::stage_all_untracked(&git)).await
}

pub(crate) fn unstage_paths(git: &ggs_git::runner::Git, paths: &[String]) -> Result<(), String> {
    refuse_undecodable("Unstage", paths)?;
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    // Try `git reset -q HEAD` first so the normal case avoids an extra `rev-parse` spawn.
    // On an unborn HEAD, fall back to `git rm -q --cached`.
    match run_pathspec_stdin(git, &["reset", "-q", "HEAD"], &["reset", "-q", "HEAD", "--"], &refs) {
        Ok(()) => Ok(()),
        Err(error) => {
            if git.run(&["rev-parse", "-q", "--verify", "HEAD"]).is_err() {
                run_chunked(git, &["rm", "-q", "--cached", "--"], &refs)
            } else {
                Err(error)
            }
        }
    }
}

#[tauri::command]
pub async fn git_unstage(
    roots: State<'_, WorkspaceRoots>,
    paths: Vec<String>,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || unstage_paths(&git, &paths)).await
}

#[tauri::command]
pub async fn git_unstage_all(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || match git.run(&["reset", "-q", "HEAD"]) {
        Ok(()) => Ok(()),
        Err(error) => {
            if git.run(&["rev-parse", "-q", "--verify", "HEAD"]).is_err() {
                git.run(&["rm", "-q", "--cached", "-r", "--", "."])
            } else {
                Err(error)
            }
        }
    })
    .await
}

/// Commit the index (`amend` re-does the last commit, `signoff` adds the
/// `Signed-off-by:` trailer). An empty message aborts with git's own complaint, shown by
/// the view.
pub(crate) fn commit_index(
    git: &ggs_git::runner::Git,
    message: &str,
    amend: bool,
    signoff: bool,
) -> Result<(), String> {
    if amend && message.is_empty() {
        // `--amend -m ""` aborts with git's empty-message complaint; `--no-edit` keeps the
        // original message, which is what an amend without a new message means.
        let mut args = vec!["commit", "--amend", "--no-edit"];
        if signoff {
            args.push("--signoff");
        }
        return git.run(&args);
    }
    // The message rides git's stdin (`-F -`), never the command line: Windows caps a
    // spawn's command line at 32 767 characters, and a long message pasted into the box
    // used to fail the spawn itself with error 206 before git ever ran.
    let mut args: Vec<&str> = vec!["commit", "-F", "-"];
    if amend {
        args.push("--amend");
    }
    if signoff {
        args.push("--signoff");
    }
    git.run_input(&args, message.as_bytes())
}

#[tauri::command]
pub async fn git_commit(
    roots: State<'_, WorkspaceRoots>,
    message: String,
    amend: bool,
    signoff: Option<bool>,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || commit_index(&git, &message, amend, signoff == Some(true))).await
}

/// Delete an untracked path through the same Recycle Bin / Trash engine the view's own
/// "Delete File" (`delete_path`) uses — a discarded untracked file is restorable like any
/// deleted one, where the platform keeps a trash. (The discard-all clean half still runs
/// `git clean`, whose confirmation keeps its irreversible wording.)
fn discard_untracked(path: &str, full: &Path) -> Result<(), String> {
    // The metadata read keeps a missing path's own complaint before the trash is asked.
    if let Err(e) = std::fs::symlink_metadata(full) {
        return Err(format!("{path}: {e}"));
    }
    trash::delete(full).map_err(|e| format!("{path}: could not move to the Recycle Bin: {e}"))
}

/// Discard a path's unstaged changes (`git restore`), or send an untracked file to the
/// Recycle Bin — the destructive half is why the view confirms before calling this.
#[tauri::command]
pub async fn git_discard(
    roots: State<'_, WorkspaceRoots>,
    path: String,
    untracked: bool,
    repo: Option<String>,
) -> Result<(), String> {
    // The decode-replacement guard covers both halves: a trash delete of the mangled
    // name would fail the same "no such file" way a restore would.
    refuse_undecodable("Discard", std::slice::from_ref(&path))?;
    if untracked {
        let full = Path::new(&open_repo(&roots, repo)?).join(&path);
        run_blocking(move || discard_untracked(&path, &full)).await
    } else {
        let git = git(&roots, repo)?;
        run_blocking(move || git.run(&["restore", "--", &path])).await
    }
}

/// Discard every unstaged change and delete every untracked file (`git clean`). With explicit
/// lists the operation is limited to those paths: the Source Control view's "Discard All" passes
/// them during a merge, where a pathspec-less `git restore -- .` aborts on the first unmerged
/// path and discards nothing at all.
#[tauri::command]
pub async fn git_discard_all(
    roots: State<'_, WorkspaceRoots>,
    restore: Option<Vec<String>>,
    clean: Option<Vec<String>>,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || match (&restore, &clean) {
        (None, None) => {
            git.run(&["restore", "--", "."])?;
            git.run(&["clean", "-fdq"])
        }
        _ => discard_paths(
            &git,
            &restore.unwrap_or_default(),
            &clean.unwrap_or_default(),
        ),
    })
    .await
}

/// Restore the listed tracked paths and delete the listed untracked ones (empty lists skip
/// their half) — the path-limited form of discard-all. Both halves are incremental, so the
/// batches ride the byte-bounded chunks ([`ggs_git::runner::run_chunked`]) and the same
/// decode-replacement guard the other writes carry.
pub(crate) fn discard_paths(git: &Git, restore: &[String], clean: &[String]) -> Result<(), String> {
    refuse_undecodable("Discard", &[restore, clean].concat())?;
    if !restore.is_empty() {
        let refs: Vec<&str> = restore.iter().map(String::as_str).collect();
        run_chunked(git, &["restore", "--"], &refs)?;
    }
    if !clean.is_empty() {
        let refs: Vec<&str> = clean.iter().map(String::as_str).collect();
        run_chunked(git, &["clean", "-fdq", "--"], &refs)?;
    }
    Ok(())
}

/* ---------- The "..." menu (scm_ops) ---------- */

#[tauri::command]
pub async fn scm_branches(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<Vec<ops::BranchInfo>, String> {
    let git = git(&roots, repo)?;
    tauri::async_runtime::spawn_blocking(move || ops::branches(&git))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn scm_remotes(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<Vec<ops::RemoteInfo>, String> {
    let git = git(&roots, repo)?;
    tauri::async_runtime::spawn_blocking(move || ops::remotes(&git))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn scm_stashes(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<Vec<ops::StashInfo>, String> {
    let git = git(&roots, repo)?;
    tauri::async_runtime::spawn_blocking(move || ops::stashes(&git))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn scm_tags(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<Vec<String>, String> {
    let git = git(&roots, repo)?;
    tauri::async_runtime::spawn_blocking(move || ops::tags(&git))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn scm_pull(
    roots: State<'_, WorkspaceRoots>,
    remote: Option<String>,
    branch: Option<String>,
    rebase: bool,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    // Pull/push/fetch wait on the network: off the async runtime's workers, the same way
    // `scm_status` and `file_log` run their git (a blocking worker starves every other
    // IPC command, the watcher-paced status refresh included).
    tauri::async_runtime::spawn_blocking(move || {
        ops::pull(&git, remote.as_deref(), branch.as_deref(), rebase)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn scm_push(
    roots: State<'_, WorkspaceRoots>,
    remote: Option<String>,
    set_upstream: bool,
    force: bool,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    tauri::async_runtime::spawn_blocking(move || {
        ops::push(&git, remote.as_deref(), set_upstream, force)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn scm_sync(
    roots: State<'_, WorkspaceRoots>,
    rebase: bool,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    tauri::async_runtime::spawn_blocking(move || ops::sync(&git, rebase))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn scm_fetch(
    roots: State<'_, WorkspaceRoots>,
    remote: Option<String>,
    prune: bool,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    tauri::async_runtime::spawn_blocking(move || ops::fetch(&git, remote.as_deref(), prune))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn scm_checkout(
    roots: State<'_, WorkspaceRoots>,
    name: String,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::checkout(&git, &name)).await
}

#[tauri::command]
pub async fn scm_create_branch(
    roots: State<'_, WorkspaceRoots>,
    name: String,
    from: Option<String>,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::create_branch(&git, &name, from.as_deref())).await
}

#[tauri::command]
pub async fn scm_amend_last_commit(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::amend_last_commit(&git)).await
}

#[tauri::command]
pub async fn scm_reset_to_remote(
    roots: State<'_, WorkspaceRoots>,
    repo: Option<String>,
) -> Result<String, String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::reset_to_remote(&git)).await
}

#[tauri::command]
pub async fn scm_cherry_pick(
    roots: State<'_, WorkspaceRoots>,
    target: String,
    repo: Option<String>,
) -> Result<String, String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::cherry_pick(&git, &target)).await
}

#[tauri::command]
pub async fn scm_revert_commit(
    roots: State<'_, WorkspaceRoots>,
    target: String,
    repo: Option<String>,
) -> Result<String, String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::revert_commit(&git, &target)).await
}

#[tauri::command]
pub async fn scm_reset_ref(
    roots: State<'_, WorkspaceRoots>,
    target: String,
    mode: String,
    repo: Option<String>,
) -> Result<(), String> {
    let mode = ops::ResetMode::parse(&mode)?;
    let git = git(&roots, repo)?;
    run_blocking(move || ops::reset_ref(&git, &target, mode)).await
}

#[tauri::command]
pub async fn scm_branch_merged(
    roots: State<'_, WorkspaceRoots>,
    branch_name: String,
    repo: Option<String>,
) -> Result<bool, String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::branch_merged(&git, &branch_name)).await
}

#[tauri::command]
pub async fn scm_push_branch(
    roots: State<'_, WorkspaceRoots>,
    remote: String,
    branch: String,
    force: bool,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::push_branch(&git, &remote, &branch, force)).await
}

#[tauri::command]
pub async fn scm_push_tags(
    roots: State<'_, WorkspaceRoots>,
    remote: String,
    repo: Option<String>,
) -> Result<(), String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::push_tags(&git, &remote)).await
}

/// Clone into `parent`; the new repository's path is returned for the app to open. The
/// clone waits on the network — off the main thread, like every other blocking body in
/// this file: a synchronous command freezes the window the whole transfer long.
#[tauri::command]
pub async fn scm_clone(
    url: String,
    parent: String,
    name: Option<String>,
) -> Result<String, String> {
    run_blocking(move || {
        ops::clone(&url, Path::new(&parent), name.as_deref(), &[]).map(|p| p.display().to_string())
    })
    .await
}

#[tauri::command]
pub async fn gerrit_install_hook(
    roots: State<'_, WorkspaceRoots>,
    remote: String,
    repo: Option<String>,
) -> Result<bool, String> {
    let repo_path = open_repo(&roots, repo)?;
    // The hook download is network I/O on a blocking socket (ureq): off the async
    // runtime's workers, like every other git-and-IO body in this file.
    run_blocking(move || {
        let git = Git::new(&repo_path);
        let url = ops::gerrit_hook_url(&git, &remote, "commit-msg")?;
        let content = ureq::get(&url)
            .call()
            .and_then(|mut response| response.body_mut().read_to_string())
            .map_err(|e| format!("Unable to download the commit-msg hook from {url}: {e}"))?;
        ops::gerrit_install_hook_with(&git, "commit-msg", &content)
    })
    .await
}

#[tauri::command]
pub async fn gerrit_push_ref(
    roots: State<'_, WorkspaceRoots>,
    remote: String,
    repo: Option<String>,
) -> Result<Option<String>, String> {
    let git = git(&roots, repo)?;
    run_blocking(move || ops::gerrit_push_ref(&git, &remote)).await
}

/// The "Git" output channel: everything git printed so far.
/// One line's last change, for the blame gutter.
#[derive(serde::Serialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BlameLine {
    pub hash: String,
    pub author: String,
    /// Seconds since the epoch.
    pub time: i64,
    pub summary: String,
}

/// Parse `git blame --porcelain` output into one entry per line of the file. The porcelain
/// format repeats a commit's headers only the first time it appears, so they are remembered
/// per hash; an all-zero hash marks uncommitted lines.
pub(crate) fn parse_blame(porcelain: &str) -> Vec<BlameLine> {
    use std::collections::HashMap;
    let mut known: HashMap<String, (String, i64, String)> = HashMap::new();
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    for line in porcelain.lines() {
        if let Some(text) = line.strip_prefix('\t') {
            let _ = text;
            if let Some(hash) = current.take() {
                let (author, time, summary) = known.get(&hash).cloned().unwrap_or_default();
                out.push(BlameLine {
                    hash,
                    author,
                    time,
                    summary,
                });
            }
            continue;
        }
        if current.is_none() {
            // "<hash> <orig> <final> [<count>]" opens a line group.
            if let Some(hash) = line.split(' ').next().filter(|h| {
                (40..=64).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_hexdigit())
            }) {
                current = Some(hash.to_owned());
                known.entry(hash.to_owned()).or_default();
            }
            continue;
        }
        let Some(hash) = current.as_ref() else {
            continue;
        };
        let entry = known.entry(hash.clone()).or_default();
        if let Some(author) = line.strip_prefix("author ") {
            entry.0 = author.to_owned();
        } else if let Some(time) = line.strip_prefix("author-time ") {
            entry.1 = time.trim().parse().unwrap_or(0);
        } else if let Some(summary) = line.strip_prefix("summary ") {
            entry.2 = summary.to_owned();
        }
    }
    out
}

/// Who last changed every line of a file in the working tree (`git blame --porcelain`).
#[tauri::command]
pub async fn scm_blame(
    roots: State<'_, WorkspaceRoots>,
    path: String,
    repo: Option<String>,
) -> Result<Vec<BlameLine>, String> {
    let git = git(&roots, repo)?;
    // Blame of a large file runs seconds to minutes — off the async runtime's workers,
    // the same way `scm_status` and `file_log` run theirs (a blocking worker starves
    // every other IPC command, the watcher-paced status refresh included).
    tauri::async_runtime::spawn_blocking(move || {
        let output = git.output(&["blame", "--porcelain", "--", &path])?;
        Ok(parse_blame(&output))
    })
    .await
    .map_err(|error| format!("blame failed: {error}"))?
}

#[tauri::command]
pub fn git_output_log() -> Vec<String> {
    ggs_git::runner::log_lines()
}

#[tauri::command]
pub fn git_output_clear() {
    ggs_git::runner::clear_log();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_git_helpers::*;
    use ggs_testkit::Scratch;

    #[test]
    fn amend_without_a_message_keeps_the_original_one() {
        let scratch = Scratch::new("amend-empty");
        let git = scratch.repo("repo");
        commit(&git, "a.txt", "1\n", "first words");
        write(&git, "a.txt", "2\n");
        git.run(&["add", "--", "a.txt"]).unwrap();
        commit_index(&git, "", true, false).unwrap();
        assert_eq!(subject(&git, "HEAD"), "first words");
        commit_index(&git, "reworded", true, false).unwrap();
        assert_eq!(subject(&git, "HEAD"), "reworded");
    }

    #[test]
    fn a_signed_off_commit_carries_the_trailer() {
        let scratch = Scratch::new("commit-signoff");
        let git = scratch.repo("repo");
        commit(&git, "a.txt", "1\n", "base");
        write(&git, "a.txt", "2\n");
        git.run(&["add", "--", "a.txt"]).unwrap();
        commit_index(&git, "signed work", false, true).unwrap();
        let body = git.output(&["log", "-1", "--format=%B"]).unwrap();
        assert!(body.starts_with("signed work"), "{body}");
        assert!(body.contains("Signed-off-by:"), "{body}");

        // An amend without a message keeps both the original message and the trailer.
        commit_index(&git, "", true, true).unwrap();
        let body = git.output(&["log", "-1", "--format=%B"]).unwrap();
        assert!(body.contains("signed work"), "{body}");
        assert!(body.contains("Signed-off-by:"), "{body}");

        // The plain commit stays trailer-free.
        write(&git, "a.txt", "3\n");
        git.run(&["add", "--", "a.txt"]).unwrap();
        commit_index(&git, "unsigned", false, false).unwrap();
        assert!(!git
            .output(&["log", "-1", "--format=%B"])
            .unwrap()
            .contains("Signed-off-by:"));
    }

    #[test]
    fn a_message_longer_than_the_windows_command_line_still_commits() {
        let scratch = Scratch::new("commit-long-message");
        let git = scratch.repo("repo");
        commit(&git, "a.txt", "1\n", "base");
        write(&git, "a.txt", "2\n");
        git.run(&["add", "--", "a.txt"]).unwrap();
        // 32 767 characters is Windows' whole-command-line ceiling; past it, a message
        // riding `-m` failed the spawn itself with error 206 before git ever ran. The
        // message rides git's stdin (`-F -`) now.
        let message = "m".repeat(40_000);
        commit_index(&git, &message, false, false).unwrap();
        let body = git.output(&["log", "-1", "--format=%B"]).unwrap();
        assert_eq!(body.trim_end(), message);
    }

    #[test]
    fn unstage_works_both_before_and_after_the_first_commit() {
        let scratch = Scratch::new("unstage-unborn");
        let path = scratch.path("repo");
        std::fs::create_dir_all(&path).unwrap();
        let git = scratch.git(&path);
        git.run(&["init", "-q", "-b", "main"]).unwrap();

        // Before any commit exists, HEAD cannot be reset against: the file must still
        // unstaged without an error.
        write(&git, "a.txt", "hello\n");
        git.run(&["add", "--", "a.txt"]).unwrap();
        unstage_paths(&git, &["a.txt".to_owned()]).unwrap();
        assert!(git
            .output(&["ls-files", "--", "a.txt"])
            .unwrap()
            .trim()
            .is_empty());

        commit(&git, "a.txt", "hello\n", "initial");
        write(&git, "a.txt", "changed\n");
        git.run(&["add", "--", "a.txt"]).unwrap();
        unstage_paths(&git, &["a.txt".to_owned()]).unwrap();
        assert_eq!(
            git.output(&["diff", "--name-only", "--cached"])
                .unwrap()
                .trim(),
            ""
        );
    }

    use ggs_git::runner::is_valid_commit_hash;

    #[test]
    fn discard_paths_leaves_unmerged_and_unlisted_paths_alone() {
        let scratch = Scratch::new("discard-paths");
        let git = scratch.repo("repo");
        commit(&git, "keep.txt", "keep\n", "add keep");
        commit(&git, "conf.txt", "base\n", "base");
        git.run(&["checkout", "-q", "-b", "side"]).unwrap();
        commit(&git, "conf.txt", "side\n", "side");
        git.run(&["checkout", "-q", "main"]).unwrap();
        commit(&git, "conf.txt", "main\n", "main");
        assert!(
            git.run(&["merge", "side"]).is_err(),
            "the merge stops on the conflict"
        );

        write(&git, "README.md", "edited\n");
        write(&git, "keep.txt", "changed\n");
        write(&git, "new.txt", "new\n");
        // The premise: the wholesale form fails outright while a conflict is pending.
        assert!(git.run(&["restore", "--", "."]).is_err());
        write(&git, "README.md", "edited\n");
        write(&git, "keep.txt", "changed\n");
        write(&git, "new.txt", "new\n");

        discard_paths(&git, &["README.md".to_owned()], &["new.txt".to_owned()]).unwrap();
        assert_eq!(
            std::fs::read_to_string(git.repo.join("README.md")).unwrap(),
            "hello\n",
            "the listed tracked path is restored"
        );
        assert!(
            !git.repo.join("new.txt").exists(),
            "the listed untracked path is deleted"
        );
        assert_eq!(
            std::fs::read_to_string(git.repo.join("keep.txt")).unwrap(),
            "changed\n",
            "an unlisted modification survives"
        );
        let conf = std::fs::read_to_string(git.repo.join("conf.txt")).unwrap();
        assert!(
            conf.contains("<<<<<<<"),
            "the conflicted file keeps its markers"
        );
        assert!(
            !git.output(&["ls-files", "-u"]).unwrap().trim().is_empty(),
            "the path stays unmerged"
        );
    }

    #[test]
    fn commit_hash_validation_accepts_sha256_lengths() {
        assert!(is_valid_commit_hash("abcd"));
        assert!(is_valid_commit_hash(&"a".repeat(40)));
        assert!(is_valid_commit_hash(&"a".repeat(64)));
        assert!(!is_valid_commit_hash("abc"));
        assert!(!is_valid_commit_hash(&"a".repeat(65)));
        assert!(!is_valid_commit_hash(&"g".repeat(40)));
    }

    #[test]
    fn an_untracked_discard_moves_the_path_to_the_trash_like_delete_file() {
        let scratch = Scratch::new("discard-untracked-trash");
        let git = scratch.repo("repo");
        // A file and a folder both go through the Recycle Bin engine the view's own
        // "Delete File" uses — never removed outright.
        write(&git, "scratch.txt", "keepable\n");
        let file = git.repo.join("scratch.txt");
        discard_untracked("scratch.txt", &file).unwrap();
        assert!(!file.exists(), "the path left the working tree");

        std::fs::create_dir_all(git.repo.join("scratchdir")).unwrap();
        write(&git, "scratchdir/nested.txt", "nested\n");
        let dir = git.repo.join("scratchdir");
        discard_untracked("scratchdir", &dir).unwrap();
        assert!(!dir.exists(), "the folder went whole");

        // A missing path keeps its own complaint.
        assert!(discard_untracked("gone.txt", &git.repo.join("gone.txt")).is_err());
    }

    /// A stage batch of hundreds of paths splits into byte-bounded chunks
    /// ([`ggs_git::runner::run_chunked`]) and still stages everything — one argument per
    /// path on a single command line walked into Windows' 32 767-character CreateProcess
    /// ceiling on exactly this shape, and the runner's error-206 ladder cannot rescue
    /// argument length.
    #[test]
    fn a_stage_of_many_paths_chunks_the_spawn_and_stages_everything() {
        let scratch = Scratch::new("stage-many-paths");
        let git = scratch.repo("repo");
        // 240 tracked-side edits whose names are long enough that the batch cannot fit
        // one spawn's command line: each ~70 bytes, the whole listing several times past
        // the 8 000-byte chunk budget — several spawns, one outcome.
        let mut paths = Vec::new();
        for i in 0..240 {
            let name = format!("{}{i}.txt", "m".repeat(70));
            write(&git, &name, "edited\n");
            paths.push(name);
        }
        stage_paths(&git, &paths).unwrap();
        let staged = git.output(&["diff", "--name-only", "--cached"]).unwrap();
        for path in &paths {
            assert!(staged.contains(path.as_str()), "{path} must be staged");
        }
        assert_eq!(staged.lines().count(), paths.len(), "nothing else joined");
    }

    /// The chunked unstage matches single-path semantics: one call over a batch leaves
    /// the index exactly as unstaging every path one at a time would, and the working
    /// tree keeps every file.
    #[test]
    fn a_chunked_unstage_matches_single_path_semantics() {
        let scratch = Scratch::new("unstage-chunked");
        let batch = scratch.repo("batch");
        let singles = scratch.repo("singles");
        // The same listing twice, each name long enough that one spawn cannot carry the
        // whole batch (the chunk budget is byte-based; a name-heavy listing splits).
        let mut paths = Vec::new();
        for i in 0..120 {
            let name = format!("{}{i}.txt", "n".repeat(70));
            paths.push(name);
        }
        for git in [&batch, &singles] {
            for path in &paths {
                write(git, path, "staged\n");
            }
            stage_paths(git, &paths).unwrap();
        }

        // One unstage call over the whole batch…
        unstage_paths(&batch, &paths).unwrap();
        // …versus one call per path.
        for path in &paths {
            unstage_paths(&singles, std::slice::from_ref(path)).unwrap();
        }

        // Identical outcomes: nothing staged in either, and identical trees.
        for (label, git) in [("batch", &batch), ("singles", &singles)] {
            assert!(
                git.output(&["diff", "--name-only", "--cached"])
                    .unwrap()
                    .trim()
                    .is_empty(),
                "{label}: nothing stays staged"
            );
            for path in &paths {
                assert_eq!(
                    std::fs::read_to_string(git.repo.join(path)).unwrap(),
                    "staged\n",
                    "{label}: the file keeps its working-tree content"
                );
            }
        }
    }

    /// The decode-replacement guard: a path git cannot address by the name it reported
    /// refuses every write that names it — the error says so and names the path — instead
    /// of failing in git with a "pathspec did not match" that names nothing useful.
    #[test]
    fn the_batch_writes_refuse_a_path_git_cannot_decode() {
        let scratch = Scratch::new("undecodable-guard");
        let git = scratch.repo("repo");
        write(&git, "good.txt", "keep\n");
        git.run(&["add", "--", "good.txt"]).unwrap();

        let mangled = format!("{}bad.txt", ggs_git::runner::REPLACEMENT_CHAR);
        let error = stage_paths(&git, std::slice::from_ref(&mangled)).unwrap_err();
        assert!(
            error.contains("U+FFFD") && error.contains(&mangled),
            "{error}"
        );
        assert!(unstage_paths(&git, std::slice::from_ref(&mangled))
            .unwrap_err()
            .contains("U+FFFD"));
        assert!(discard_paths(&git, std::slice::from_ref(&mangled), &[])
            .unwrap_err()
            .contains("U+FFFD"));
        assert!(discard_paths(&git, &[], std::slice::from_ref(&mangled))
            .unwrap_err()
            .contains("U+FFFD"));

        // The good path next to the bad one keeps its own refusal too: a batch naming an
        // unaddressable path aborts whole, it does not half-apply.
        let error = stage_paths(&git, &["good.txt".to_owned(), mangled.clone()]).unwrap_err();
        assert!(error.contains("U+FFFD"), "{error}");
        let staged = git.output(&["diff", "--name-only", "--cached"]).unwrap();
        assert_eq!(
            staged.trim(),
            "good.txt",
            "the refusal fires before anything new is staged (the setup's own stage is all)"
        );
    }
    /* ---------- scm_diff ---------- */

    fn side(revision: &str, path: &str) -> DiffSideSpec {
        DiffSideSpec {
            revision: revision.to_owned(),
            path: path.to_owned(),
            text: None,
        }
    }

    fn hunks_of(d: &LineDiff) -> Vec<(u32, u32, u32, u32)> {
        d.hunks
            .iter()
            .map(|h| (h.old_start, h.old_lines, h.new_start, h.new_lines))
            .collect()
    }

    #[test]
    fn scm_diff_reads_revisions_the_way_the_editor_does() {
        let scratch = Scratch::new("scm-diff-sides");
        let git = scratch.repo("repo");
        commit(&git, "a.txt", "one\n\ntwo\n\nthree\n", "first");
        write(&git, "a.txt", "ONE\n\ntwo\n\nTHREE\n");
        let repo = &scratch.path("repo").display().to_string();
        // The working tree against HEAD: two edits across blank lines stay two hunks.
        let d = scm_diff_impl(
            repo,
            &side("HEAD", "a.txt"),
            &side("*", "a.txt"),
            DiffOptions::default(),
        )
        .unwrap();
        assert_eq!(hunks_of(&d), vec![(1, 1, 1, 1), (5, 1, 5, 1)]);
        // The staged half against HEAD carries the edit; the index side reads through
        // the same runner.
        git.run(&["add", "--", "a.txt"]).unwrap();
        let d = scm_diff_impl(
            repo,
            &side("HEAD", "a.txt"),
            &side(":index", "a.txt"),
            DiffOptions::default(),
        )
        .unwrap();
        assert_eq!(hunks_of(&d), vec![(1, 1, 1, 1), (5, 1, 5, 1)]);
        // The live buffer overrides a read, so an unsaved edit re-diffs without the disk
        // (the buffer half-matches: only the fifth line differs from HEAD).
        let mut buffered = side("*", "a.txt");
        buffered.text = Some("ONE\n\ntwo\n\nthree\n".to_owned());
        let d = scm_diff_impl(
            repo,
            &side("HEAD", "a.txt"),
            &buffered,
            DiffOptions::default(),
        )
        .unwrap();
        assert_eq!(hunks_of(&d), vec![(1, 1, 1, 1)]);
        // The ignore options fold the comparison, never the texts.
        let d = scm_diff_impl(
            repo,
            &side("HEAD", "a.txt"),
            &side("*", "a.txt"),
            DiffOptions {
                ignore_whitespace: true,
                ignore_case: true,
            },
        )
        .unwrap();
        assert!(d.hunks.is_empty());
        // A path absent at a revision is the empty side of an added file. (The commit
        // sweeps the staged a.txt too — a plain `git commit` commits the whole index —
        // which nothing past this point leans on.)
        commit(&git, "new.txt", "fresh\n", "add");
        let d = scm_diff_impl(
            repo,
            &side("HEAD^", "new.txt"),
            &side("HEAD", "new.txt"),
            DiffOptions::default(),
        )
        .unwrap();
        assert_eq!(hunks_of(&d), vec![(0, 0, 1, 1)]);
    }

    #[test]
    fn scm_diff_reports_binary_instead_of_line_hunks() {
        let scratch = Scratch::new("scm-diff-binary");
        let git = scratch.repo("repo");
        commit(&git, "bin.dat", "ok\x00not text", "add binary");
        write(&git, "bin.dat", "ok\x00changed bytes");
        let repo = &scratch.path("repo").display().to_string();
        let d = scm_diff_impl(
            repo,
            &side("HEAD", "bin.dat"),
            &side("*", "bin.dat"),
            DiffOptions::default(),
        )
        .unwrap();
        assert!(d.binary);
        assert!(d.hunks.is_empty());
    }

    #[test]
    fn scm_diff_counts_the_lines_each_side_gained() {
        let scratch = Scratch::new("scm-diff-stats");
        let git = scratch.repo("repo");
        commit(&git, "a.txt", "keep\n", "first");
        write(&git, "a.txt", "keep\nadded one\nadded two\n");
        let repo = &scratch.path("repo").display().to_string();
        let d = scm_diff_impl(
            repo,
            &side("HEAD", "a.txt"),
            &side("*", "a.txt"),
            DiffOptions::default(),
        )
        .unwrap();
        assert_eq!((d.additions, d.deletions), (2, 0));
    }

    #[test]
    fn scm_open_diff_packs_both_sides_and_hunks_in_one_raw_payload() {
        let scratch = Scratch::new("scm-open-diff");
        let git = scratch.repo("repo");
        commit(&git, "a.txt", "alpha\nbeta\n", "first");
        write(&git, "a.txt", "alpha\nBETA\ngamma\n");
        let repo = scratch.path("repo").display().to_string();
        let left = OpenDiffSideSpec {
            revision: "HEAD".to_owned(),
            path: "a.txt".to_owned(),
            exists: true,
        };
        let right = OpenDiffSideSpec {
            revision: "*".to_owned(),
            path: "a.txt".to_owned(),
            exists: true,
        };
        let bytes = scm_open_diff_impl(&repo, &left, &right, DiffOptions::default()).unwrap();
        let header_len = u64::from_le_bytes(bytes[0..8].try_into().unwrap()) as usize;
        let header: serde_json::Value =
            serde_json::from_slice(&bytes[8..8 + header_len]).unwrap();
        let left_len = header["leftLen"].as_u64().unwrap() as usize;
        let right_len = header["rightLen"].as_u64().unwrap() as usize;
        let left_str = std::str::from_utf8(&bytes[8 + header_len..8 + header_len + left_len]).unwrap();
        let right_str = std::str::from_utf8(
            &bytes[8 + header_len + left_len..8 + header_len + left_len + right_len],
        )
        .unwrap();
        assert_eq!(left_str, "alpha\nbeta\n");
        assert_eq!(right_str, "alpha\nBETA\ngamma\n");
        assert_eq!(header["diff"]["additions"], 2);
        assert_eq!(header["diff"]["deletions"], 1);
        assert_eq!(header["diff"]["hunks"].as_array().unwrap().len(), 1);

        // Path traversal on working-tree side is refused.
        let escaped = OpenDiffSideSpec {
            revision: "*".to_owned(),
            path: "../outside.txt".to_owned(),
            exists: true,
        };
        assert!(scm_open_diff_impl(&repo, &left, &escaped, DiffOptions::default()).is_err());
    }

    #[test]
    fn scm_open_diff_handles_binary_and_submodule_without_error() {
        let scratch = Scratch::new("scm-open-diff-bin-sub");
        let sub_src = scratch.repo("subsrc");
        let oid1 = commit(&sub_src, "f.txt", "v1\n", "sub v1");
        let git = scratch.repo("repo");
        std::fs::write(git.repo.join("data.bin"), b"\x00\x01\x02\x03").unwrap();
        git.run(&["add", "--", "data.bin"]).unwrap();
        git.run(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            &sub_src.repo.display().to_string(),
            "deps/sub",
        ])
        .unwrap();
        git.run(&["commit", "-q", "-m", "bin and sub"]).unwrap();

        // Modify binary file.
        std::fs::write(git.repo.join("data.bin"), b"\x00\xff\x02\x03").unwrap();
        let repo = git.repo.display().to_string();
        let bin_bytes = scm_open_diff_impl(
            &repo,
            &OpenDiffSideSpec {
                revision: "HEAD".to_owned(),
                path: "data.bin".to_owned(),
                exists: true,
            },
            &OpenDiffSideSpec {
                revision: "*".to_owned(),
                path: "data.bin".to_owned(),
                exists: true,
            },
            DiffOptions::default(),
        )
        .unwrap();
        let hlen = u64::from_le_bytes(bin_bytes[0..8].try_into().unwrap()) as usize;
        let header: serde_json::Value = serde_json::from_slice(&bin_bytes[8..8 + hlen]).unwrap();
        assert_eq!(header["left"]["binary"], true);
        assert_eq!(header["right"]["binary"], true);
        assert_eq!(header["diff"]["binary"], true);

        // Advance submodule commit in working tree — through the scratch's git, whose
        // env carries the commit identity: a bare Git::new has none, and a CI runner
        // without a global git identity refuses the commit (2026-12-26).
        let sub_work = scratch.git(&git.repo.join("deps/sub"));
        let oid2 = commit(&sub_work, "f.txt", "v2\n", "sub v2");
        let sub_bytes = scm_open_diff_impl(
            &repo,
            &OpenDiffSideSpec {
                revision: "HEAD".to_owned(),
                path: "deps/sub".to_owned(),
                exists: true,
            },
            &OpenDiffSideSpec {
                revision: "*".to_owned(),
                path: "deps/sub".to_owned(),
                exists: true,
            },
            DiffOptions::default(),
        )
        .unwrap();
        let shlen = u64::from_le_bytes(sub_bytes[0..8].try_into().unwrap()) as usize;
        let sheader: serde_json::Value = serde_json::from_slice(&sub_bytes[8..8 + shlen]).unwrap();
        assert_eq!(sheader["left"]["submodule"], true);
        assert_eq!(sheader["right"]["submodule"], true);
        let llen = sheader["leftLen"].as_u64().unwrap() as usize;
        let rlen = sheader["rightLen"].as_u64().unwrap() as usize;
        let ltxt = std::str::from_utf8(&sub_bytes[8 + shlen..8 + shlen + llen]).unwrap();
        let rtxt = std::str::from_utf8(&sub_bytes[8 + shlen + llen..8 + shlen + llen + rlen]).unwrap();
        assert_eq!(ltxt, format!("Subproject commit {oid1}\n"));
        assert_eq!(rtxt, format!("Subproject commit {oid2}\n"));

        // `scm_diff_impl` also handles submodules cleanly.
        let sub_diff = scm_diff_impl(
            &repo,
            &DiffSideSpec {
                revision: "HEAD".to_owned(),
                path: "deps/sub".to_owned(),
                text: None,
            },
            &DiffSideSpec {
                revision: "*".to_owned(),
                path: "deps/sub".to_owned(),
                text: None,
            },
            DiffOptions::default(),
        )
        .unwrap();
        assert!(!sub_diff.binary);
        assert_eq!((sub_diff.additions, sub_diff.deletions), (1, 1));
    }

    #[test]
    fn stage_and_unstage_many_paths_including_deleted_and_unborn_head() {
        use super::{stage_paths, unstage_paths};

        // Unborn HEAD: stage & unstage 30 untracked files cleanly.
        let unborn_scratch = Scratch::new("scm-unborn-batch");
        let unborn = unborn_scratch.path("repo");
        std::fs::create_dir_all(&unborn).unwrap();
        let ug = ggs_git::runner::Git::new(&unborn);
        ug.run(&["init", "-q", "-b", "main"]).unwrap();
        ug.run(&["config", "user.email", "t@example.com"]).unwrap();
        ug.run(&["config", "user.name", "Test"]).unwrap();
        let unborn_names: Vec<String> = (0..30).map(|i| format!("u{i}.txt")).collect();
        for name in &unborn_names {
            write(&ug, name, "hello\n");
        }
        stage_paths(&ug, &unborn_names).unwrap();
        assert_eq!(
            ug.output(&["diff", "--cached", "--name-only"])
                .unwrap()
                .lines()
                .count(),
            30
        );
        unstage_paths(&ug, &unborn_names).unwrap();
        assert!(ug
            .output(&["diff", "--cached", "--name-only"])
            .unwrap()
            .trim()
            .is_empty());

        // Normal HEAD: stage 30 paths mixing modified, untracked, and deleted files.
        let scratch = Scratch::new("scm-pathspec-batch");
        let git = scratch.repo("repo");
        for i in 0..15 {
            commit(&git, &format!("m{i}.txt"), "v1\n", "init");
        }
        for i in 0..5 {
            commit(&git, &format!("d{i}.txt"), "gone\n", "init");
        }
        let mut paths = Vec::new();
        for i in 0..15 {
            let name = format!("m{i}.txt");
            write(&git, &name, "v2\n");
            paths.push(name);
        }
        for i in 0..5 {
            let name = format!("d{i}.txt");
            std::fs::remove_file(git.repo.join(&name)).unwrap();
            paths.push(name);
        }
        for i in 0..10 {
            let name = format!("n{i}.txt");
            write(&git, &name, "new\n");
            paths.push(name);
        }
        assert_eq!(paths.len(), 30);
        stage_paths(&git, &paths).unwrap();
        assert_eq!(
            git.output(&["diff", "--cached", "--name-only"])
                .unwrap()
                .lines()
                .count(),
            30
        );
        unstage_paths(&git, &paths).unwrap();
        assert!(git
            .output(&["diff", "--cached", "--name-only"])
            .unwrap()
            .trim()
            .is_empty());
    }
}

#[cfg(test)]
mod blame_tests {
    use super::parse_blame;

    #[test]
    fn porcelain_blame_yields_one_entry_per_line_with_headers_remembered_per_commit() {
        let porcelain = "\
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 1 1 2
author Ada
author-mail <ada@example.com>
author-time 1700000000
summary first commit
filename a.txt
\tline one
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 2 2
\tline two
bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb 1 3 1
author Bob
author-time 1700005000
summary second commit
\tline three
0000000000000000000000000000000000000000 4 4 1
author Not Committed Yet
author-time 1700009000
summary Version of a.txt from a.txt
\tline four
";
        let lines = parse_blame(porcelain);
        assert_eq!(lines.len(), 4);
        assert_eq!(
            (
                lines[0].author.as_str(),
                lines[0].time,
                lines[0].summary.as_str()
            ),
            ("Ada", 1700000000, "first commit")
        );
        assert_eq!(
            lines[1].hash, lines[0].hash,
            "the second line of the group reuses the remembered headers"
        );
        assert_eq!(lines[1].author, "Ada");
        assert_eq!(lines[2].author, "Bob");
        assert!(lines[3].hash.chars().all(|c| c == '0'));
    }

    #[test]
    fn porcelain_blame_accepts_sha256_length_hashes() {
        // A SHA-256 repository's blame headers carry 64 hex digits; dropping them loses
        // every content line of the file.
        let hash = "a".repeat(64);
        let porcelain = format!("{hash} 1 1 1\nauthor Ada\nauthor-time 1700000000\nsummary sha256 commit\nfilename a.txt\n\tline one\n");
        let lines = parse_blame(&porcelain);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].hash, hash);
        assert_eq!(lines[0].author, "Ada");
        assert_eq!(lines[0].summary, "sha256 commit");
    }
}
