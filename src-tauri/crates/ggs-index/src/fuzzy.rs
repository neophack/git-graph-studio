//! Quick Open's fuzzy file matching and the editor's path completion, server-side: the file
//! list the backend already caches is scored here, so a keystroke ships ~60 rows over IPC
//! instead of the walked tree, and the scoring itself runs at Rust speed instead of in the
//! webview's event loop. The tiers mirror the TS scorer in `fuzzy.ts` (a VS Code
//! fuzzyScorer port): a label-prefix hit outranks any label hit, which outranks any
//! path-only hit - the frontend keeps the TS scorer as the fallback when no folder is open.

use serde::Serialize;

/// One ranked Quick Open row: the file's path, its label (the basename) and the matched
/// ranges within the label as [start, end) pairs the picker bolds, in UTF-16 code units -
/// the index domain JS string slicing uses.
#[derive(Serialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FuzzyFileHit {
    pub path: String,
    pub label: String,
    pub ranges: Vec<(u32, u32)>,
}

/// The tiers of the TS scorer (`fuzzy.ts`), kept apart by wide gaps so the ordering of the
/// two implementations never diverges on real queries.
const LABEL_PREFIX_SCORE: i64 = 1 << 17;
const LABEL_SCORE: i64 = 1 << 16;
const PATH_SCORE: i64 = 1 << 15;

fn is_path_separator(unit: u16) -> bool {
    unit == u16::from(b'/') || unit == u16::from(b'\\')
}

fn is_other_separator(unit: u16) -> bool {
    u8::try_from(unit).is_ok_and(|byte| b"_-. '\":".contains(&byte))
}

fn is_upper(unit: u16) -> bool {
    unit >= u16::from(b'A') && unit <= u16::from(b'Z')
}

/// A query prepared for scoring: the text as typed and its lowercase form, both as UTF-16
/// code units - the frontend's string index domain, which the TS fallback scorer iterates
/// (`charCodeAt`) and the picker's bolding slices (`label.slice(start, end)`).
struct FuzzyQuery {
    units: Vec<u16>,
    lower: Vec<u16>,
    ascii_orig: Option<Vec<u8>>,
    ascii_lower: Option<Vec<u8>>,
}

impl FuzzyQuery {
    fn new(text: &str) -> FuzzyQuery {
        let (ascii_orig, ascii_lower) = if text.is_ascii() {
            let orig = text.as_bytes().to_vec();
            let lower = orig.iter().map(|b| b.to_ascii_lowercase()).collect();
            (Some(orig), Some(lower))
        } else {
            (None, None)
        };
        FuzzyQuery {
            units: text.encode_utf16().collect(),
            lower: text.to_lowercase().encode_utf16().collect(),
            ascii_orig,
            ascii_lower,
        }
    }
}

/// ASCII fast-path for `score_label`: zero heap allocations for the 99.9% of repository
/// paths that are pure ASCII (UTF-16 offsets equal byte offsets).
fn score_label_ascii(label: &[u8], query_orig: &[u8], query_lower: &[u8]) -> Option<(i64, Vec<u32>)> {
    if query_lower.len() > label.len() {
        return None;
    }
    let mut positions = Vec::with_capacity(query_lower.len());
    let mut score: i64 = 0;
    let mut run: i64 = 0;
    let mut at = 0usize;
    for (index, &wanted) in query_lower.iter().enumerate() {
        let mut found = None;
        for (offset, &b) in label.iter().enumerate().skip(at) {
            if b.to_ascii_lowercase() == wanted {
                found = Some(offset);
                break;
            }
        }
        let hit = found?;
        if hit > at {
            run = 0;
        }
        score += 1;
        if query_orig.get(index).copied() == Some(label[hit]) {
            score += 1;
        }
        if run > 0 {
            score += run.min(3) * 6 + (run - 3).max(0) * 3;
        }
        if hit == 0 {
            score += 8;
        } else {
            let prev = label[hit - 1].to_ascii_lowercase();
            if prev == b'/' || prev == b'\\' {
                score += 5;
            } else if b"_-. '\":".contains(&prev) {
                score += 4;
            } else if run == 0 && label[hit].is_ascii_uppercase() {
                score += 2;
            }
        }
        positions.push(hit as u32);
        run += 1;
        at = hit + 1;
    }
    Some((score, positions))
}

/// Score `query` against `label` as a case-insensitive subsequence, mirroring the TS
/// scorer's `scoreSequence`: +1 per matched character, +1 for an exact-case match, a
/// steepening bonus for a consecutive run, +8 at the string start, +5 after a path
/// separator, +4 after `_`/`-`/`.`/space, +2 for a camelCase hump outside a run. Matching
/// runs over the lowercased UTF-16 code units, so `Échange.ts` matches `éch` and the
/// returned positions slice the label correctly in JS. Returns the score and the matched
/// positions, or None when the query is not a subsequence of the label.
fn score_label(label: &str, query: &FuzzyQuery) -> Option<(i64, Vec<u32>)> {
    if query.lower.is_empty() {
        return Some((0, Vec::new()));
    }
    if label.is_ascii() && query.ascii_orig.is_some() {
        return score_label_ascii(
            label.as_bytes(),
            query.ascii_orig.as_deref().unwrap(),
            query.ascii_lower.as_deref().unwrap(),
        );
    }
    let units: Vec<u16> = label.encode_utf16().collect();
    let lower: Vec<u16> = label.to_lowercase().encode_utf16().collect();
    if query.lower.len() > lower.len() {
        return None;
    }
    let mut positions = Vec::with_capacity(query.lower.len());
    let mut score: i64 = 0;
    let mut run: i64 = 0;
    let mut at = 0usize;
    for (index, &wanted) in query.lower.iter().enumerate() {
        let mut found = None;
        for (offset, &unit) in lower.iter().enumerate().skip(at) {
            if unit == wanted {
                found = Some(offset);
                break;
            }
        }
        let hit = found?;
        if hit > at {
            run = 0; // a gap before this match breaks the consecutive run
        }
        score += 1;
        if query.units.get(index) == units.get(hit) {
            score += 1; // exact case
        }
        if run > 0 {
            score += run.min(3) * 6 + (run - 3).max(0) * 3; // a consecutive run, steepening
        }
        if hit == 0 {
            score += 8;
        } else if is_path_separator(lower[hit - 1]) {
            score += 5;
        } else if is_other_separator(lower[hit - 1]) {
            score += 4;
        } else if run == 0 && units.get(hit).is_some_and(|&unit| is_upper(unit)) {
            score += 2; // a camelCase hump
        }
        positions.push(hit as u32);
        run += 1;
        at = hit + 1;
    }
    Some((score, positions))
}

/// Score one file for a query: the label tiers first, the path around the label as the
/// lowest tier. The ranges are the matched label characters in label coordinates — label
/// hits carry their own positions, a path hit the characters landing inside the basename,
/// shifted out of path coordinates (the TS fallback's rule, `fuzzy.ts`'s path branch), so
/// the picker bolds the basename whichever scorer answered.
fn score_file(
    path: &str,
    label_range: (usize, usize),
    query: &FuzzyQuery,
) -> Option<(i64, Vec<Range>)> {
    let label = &path[label_range.0..label_range.1];
    if let Some((score, positions)) = score_label(label, query) {
        let ranges = merge_positions(&positions);
        let is_prefix = if label.is_ascii() && query.ascii_lower.is_some() {
            let ql = query.ascii_lower.as_deref().unwrap();
            label.len() >= ql.len()
                && label.as_bytes()[..ql.len()]
                    .iter()
                    .zip(ql.iter())
                    .all(|(a, b)| a.to_ascii_lowercase() == *b)
        } else {
            let label_lower: Vec<u16> = label.to_lowercase().encode_utf16().collect();
            label_lower.starts_with(&query.lower)
        };
        if is_prefix {
            let label_len = if label.is_ascii() {
                label.len()
            } else {
                label.to_lowercase().encode_utf16().count()
            };
            let boost =
                (query.lower.len() as f64 * 100.0 / label_len as f64).round() as i64;
            return Some((LABEL_PREFIX_SCORE + boost + score, ranges));
        }
        return Some((LABEL_SCORE + score, ranges));
    }
    // A path hit: the whole path is the target, at the lowest tier. Whole ranges whose
    // start sits inside the basename shift into label coordinates, exactly as the TS
    // fallback filters `[start, _)` by the label offset.
    let (score, positions) = score_label(path, query)?;
    let offset = if path.is_ascii() {
        (path.len() - label.len()) as u32
    } else {
        (path.encode_utf16().count() - label.encode_utf16().count()) as u32
    };
    let ranges = merge_positions(&positions)
        .into_iter()
        .filter(|(start, _)| *start >= offset)
        .map(|(start, end)| (start - offset, end - offset))
        .collect();
    Some((score + PATH_SCORE, ranges))
}

/// A [start, end) bold range of the matched label, in UTF-16 code units.
type Range = (u32, u32);

/// One scored candidate: the tiered score, the walked list's index, and the label's
/// bold ranges.
type ScoredHit = (i64, usize, Vec<Range>);

/// The [start, end) bold ranges of the matched label positions (adjacent positions merged).
fn merge_positions(positions: &[u32]) -> Vec<Range> {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for &position in positions {
        match ranges.last_mut() {
            Some(last) if last.1 == position => last.1 = position + 1,
            _ => ranges.push((position, position + 1)),
        }
    }
    ranges
}

fn label_start_of(path: &str) -> usize {
    path.rfind(['/', '\\']).map(|at| at + 1).unwrap_or(0)
}

fn utf16_len_of(path: &str) -> usize {
    if path.is_ascii() {
        path.len()
    } else {
        path.encode_utf16().count()
    }
}

/// Quick Open's query: the open folder's file list scored, the best `limit` rows first. An
/// empty query returns the first files as walked, like the TS source does.
pub fn fuzzy_hits(files: &[String], query: &str, limit: usize) -> Vec<FuzzyFileHit> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return files
            .iter()
            .take(limit)
            .map(|path| {
                let start = label_start_of(path);
                FuzzyFileHit {
                    path: path.clone(),
                    label: path[start..].to_owned(),
                    ranges: Vec::new(),
                }
            })
            .collect();
    }

    let query = FuzzyQuery::new(trimmed);
    let mut scored: Vec<ScoredHit> = if files.len() >= 8_192 {
        use rayon::prelude::*;
        files
            .par_iter()
            .enumerate()
            .filter_map(|(index, path)| {
                let label_start = label_start_of(path);
                score_file(path, (label_start, path.len()), &query)
                    .map(|(score, ranges)| (score, index, ranges))
            })
            .collect()
    } else {
        let mut out = Vec::new();
        for (index, path) in files.iter().enumerate() {
            let label_start = label_start_of(path);
            if let Some((score, ranges)) = score_file(path, (label_start, path.len()), &query) {
                out.push((score, index, ranges));
            }
        }
        out
    };
    // VS Code's compareItemsByFuzzyScore, reduced to the file case (`compareFileMatches` in
    // fuzzy.ts): best score first, then the shorter path, then the lexicographically
    // smaller one — the same order whether the backend or the TS fallback answered. Paths
    // compare by their UTF-16 length, the picker's string index domain.
    let cmp = |a: &ScoredHit, b: &ScoredHit| {
        b.0.cmp(&a.0)
            .then_with(|| utf16_len_of(&files[a.1]).cmp(&utf16_len_of(&files[b.1])))
            .then_with(|| files[a.1].cmp(&files[b.1]))
    };
    if limit > 0 && scored.len() > limit {
        scored.select_nth_unstable_by(limit, cmp);
        scored.truncate(limit);
    }
    scored.sort_by(cmp);
    scored.truncate(limit);

    scored
        .into_iter()
        .map(|(_, index, ranges)| {
            let path = &files[index];
            let start = label_start_of(path);
            FuzzyFileHit {
                path: path.clone(),
                label: path[start..].to_owned(),
                ranges,
            }
        })
        .collect()
}

/// Multi-root Quick Open scoring: scores every open root's cached file list without
/// shipping any tree into the webview or pre-allocating joined absolute paths for
/// non-matching files. Returned paths are joined with each root's own separator so the
/// workbench opens them directly.
pub fn fuzzy_hits_multi(
    roots: &[(String, std::sync::Arc<Vec<String>>)],
    query: &str,
    limit: usize,
) -> Vec<FuzzyFileHit> {
    let join_root = |root: &str, rel: &str| -> String {
        let sep = if root.contains('\\') { '\\' } else { '/' };
        let trimmed = root.trim_end_matches(['/', '\\']);
        if sep == '\\' {
            format!("{trimmed}\\{}", rel.replace('/', "\\"))
        } else {
            format!("{trimmed}/{rel}")
        }
    };
    let trimmed = query.trim();
    if trimmed.is_empty() {
        let mut out = Vec::with_capacity(limit);
        for (root, files) in roots {
            for rel in files.iter() {
                if out.len() >= limit {
                    return out;
                }
                let start = label_start_of(rel);
                out.push(FuzzyFileHit {
                    path: join_root(root, rel),
                    label: rel[start..].to_owned(),
                    ranges: Vec::new(),
                });
            }
        }
        return out;
    }

    let query = FuzzyQuery::new(trimmed);
    let total_files: usize = roots.iter().map(|(_, f)| f.len()).sum();
    let mut scored: Vec<(i64, usize, usize, usize, Vec<Range>)> = if total_files >= 8_192 {
        use rayon::prelude::*;
        roots
            .par_iter()
            .enumerate()
            .flat_map_iter(|(root_idx, (root, files))| {
                let root_trimmed = root.trim_end_matches(['/', '\\']);
                let root_utf16 = utf16_len_of(root_trimmed) + 1;
                let hits: Vec<(i64, usize, usize, usize, Vec<Range>)> = files
                    .par_iter()
                    .enumerate()
                    .filter_map(|(file_idx, rel)| {
                        let label_start = label_start_of(rel);
                        let label = &rel[label_start..];
                        if let Some((score, ranges)) = score_file_label_only(label, &query) {
                            Some((
                                score,
                                root_utf16 + utf16_len_of(rel),
                                root_idx,
                                file_idx,
                                ranges,
                            ))
                        } else {
                            let full = join_root(root, rel);
                            let full_label_start = label_start_of(&full);
                            score_file(&full, (full_label_start, full.len()), &query)
                                .map(|(score, ranges)| (score, utf16_len_of(&full), root_idx, file_idx, ranges))
                        }
                    })
                    .collect();
                hits
            })
            .collect()
    } else {
        let mut out = Vec::new();
        for (root_idx, (root, files)) in roots.iter().enumerate() {
            let root_trimmed = root.trim_end_matches(['/', '\\']);
            let root_utf16 = utf16_len_of(root_trimmed) + 1;
            for (file_idx, rel) in files.iter().enumerate() {
                let label_start = label_start_of(rel);
                let label = &rel[label_start..];
                if let Some((score, ranges)) = score_file_label_only(label, &query) {
                    out.push((score, root_utf16 + utf16_len_of(rel), root_idx, file_idx, ranges));
                } else {
                    let full = join_root(root, rel);
                    let full_label_start = label_start_of(&full);
                    if let Some((score, ranges)) = score_file(&full, (full_label_start, full.len()), &query) {
                        out.push((score, utf16_len_of(&full), root_idx, file_idx, ranges));
                    }
                }
            }
        }
        out
    };
    let cmp = |a: &(i64, usize, usize, usize, Vec<Range>), b: &(i64, usize, usize, usize, Vec<Range>)| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| roots[a.2].0.cmp(&roots[b.2].0))
            .then_with(|| roots[a.2].1[a.3].cmp(&roots[b.2].1[b.3]))
    };
    if limit > 0 && scored.len() > limit {
        scored.select_nth_unstable_by(limit, cmp);
        scored.truncate(limit);
    }
    scored.sort_by(cmp);
    scored.truncate(limit);

    scored
        .into_iter()
        .map(|(_, _, root_idx, file_idx, ranges)| {
            let (root, files) = &roots[root_idx];
            let rel = &files[file_idx];
            let start = label_start_of(rel);
            FuzzyFileHit {
                path: join_root(root, rel),
                label: rel[start..].to_owned(),
                ranges,
            }
        })
        .collect()
}

fn score_file_label_only(label: &str, query: &FuzzyQuery) -> Option<(i64, Vec<Range>)> {
    let (score, positions) = score_label(label, query)?;
    let ranges = merge_positions(&positions);
    let is_prefix = if label.is_ascii() && query.ascii_lower.is_some() {
        let ql = query.ascii_lower.as_deref().unwrap();
        label.len() >= ql.len()
            && label.as_bytes()[..ql.len()]
                .iter()
                .zip(ql.iter())
                .all(|(a, b)| a.to_ascii_lowercase() == *b)
    } else {
        let label_lower: Vec<u16> = label.to_lowercase().encode_utf16().collect();
        label_lower.starts_with(&query.lower)
    };
    if is_prefix {
        let label_len = if label.is_ascii() {
            label.len()
        } else {
            label.to_lowercase().encode_utf16().count()
        };
        let boost = (query.lower.len() as f64 * 100.0 / label_len as f64).round() as i64;
        return Some((LABEL_PREFIX_SCORE + boost + score, ranges));
    }
    Some((LABEL_SCORE + score, ranges))
}

/// One path-completion entry: the next segment of the typed path, directories with a
/// trailing slash (the shape the editor's path source maps onto its options).
#[derive(Serialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PathEntry {
    pub label: String,
    pub is_dir: bool,
}

/// The editor's path completion over the cached file list: the entries of the typed
/// fragment's folder that share the last segment's prefix (mirrors `pathOptions` in
/// `autocomplete.ts`, which stays as the frontend's fallback).
pub fn path_entries(files: &[String], typed: &str, limit: usize) -> Vec<PathEntry> {
    if !typed.contains('/') {
        return Vec::new();
    }
    let typed = typed.strip_prefix("./").unwrap_or(typed);
    let folder_end = typed.rfind('/').map(|at| at + 1).unwrap_or(0);
    let (folder, partial) = typed.split_at(folder_end);
    let partial = partial.to_lowercase();

    // The distinct next segments under the folder, directories folding their subtree into
    // one trailing-slash entry.
    let mut entries: Vec<(String, bool)> = Vec::new();
    for file in files {
        let name = file.replace('\\', "/");
        if !folder.is_empty() && !name.starts_with(folder) {
            continue;
        }
        let rest = &name[folder.len()..];
        let Some((entry, _)) = rest.split_once('/') else {
            if rest.is_empty() || !rest.to_lowercase().starts_with(&partial) {
                continue;
            }
            push_unique(&mut entries, rest.to_owned(), false, limit);
            continue;
        };
        let directory = format!("{entry}/");
        if !entry.to_lowercase().starts_with(&partial) {
            continue;
        }
        push_unique(&mut entries, directory, true, limit);
    }
    entries
        .into_iter()
        .map(|(label, is_dir)| PathEntry { label, is_dir })
        .collect()
}

fn push_unique(entries: &mut Vec<(String, bool)>, label: String, is_dir: bool, limit: usize) {
    if entries.len() >= limit && !entries.iter().any(|(existing, _)| *existing == label) {
        return;
    }
    match entries.iter_mut().find(|(existing, _)| *existing == label) {
        Some(slot) => slot.1 |= is_dir,
        None => entries.push((label, is_dir)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(path: &str, query: &str) -> Option<i64> {
        let start = path.rfind('/').map(|at| at + 1).unwrap_or(0);
        score_file(path, (start, path.len()), &FuzzyQuery::new(query)).map(|(value, _)| value)
    }

    #[test]
    fn tiers_order_prefix_label_path() {
        let prefix = score("src/main.rs", "ma").unwrap();
        let label = score("src/perm-mangle.rs", "ma").unwrap(); // label hit, no prefix
        let path = score("src/ma/other.txt", "ma").unwrap(); // label miss, path hit
        assert!(prefix > label, "{prefix} vs {label}");
        assert!(label > path, "{label} vs {path}");
        assert!(path >= PATH_SCORE);
    }

    #[test]
    fn the_prefix_tier_is_case_insensitive() {
        // "Main.rs" must reach the prefix tier for a lowercase "ma" query, outranking a
        // mid-label hit of the same characters.
        let prefix = score("src/Main.rs", "ma").unwrap();
        let mid_label = score("src/perm-mangle.rs", "ma").unwrap();
        assert!(prefix >= LABEL_PREFIX_SCORE);
        assert!(mid_label < LABEL_PREFIX_SCORE);
        assert!(prefix > mid_label);
    }

    #[test]
    fn non_subsequences_do_not_match() {
        assert!(score("src/main.rs", "mxyz").is_none());
        assert!(score("src/main.rs", "").is_some());
    }

    #[test]
    fn consecutive_runs_score_higher() {
        let run = score("src/convert.rs", "conv").unwrap();
        let scattered = score("src/convert.rs", "cov").unwrap();
        assert!(run > scattered);
    }

    #[test]
    fn ranges_merge_adjacent_positions() {
        assert_eq!(merge_positions(&[0, 1, 2, 5]), vec![(0, 3), (5, 6)]);
        assert_eq!(merge_positions(&[]), Vec::<(u32, u32)>::new());
    }

    #[test]
    fn path_entries_list_folders_and_files_of_the_fragment() {
        let files = vec![
            "src/main.rs".to_owned(),
            "src/lib/mod.rs".to_owned(),
            "src/lib/util.rs".to_owned(),
            "README.md".to_owned(),
        ];
        let labels = |prefix: &str| {
            path_entries(&files, prefix, 200)
                .into_iter()
                .map(|entry| (entry.label, entry.is_dir))
                .collect::<Vec<_>>()
        };
        // A folder fragment lists its directory, slash-marked; a deeper fragment its files.
        assert_eq!(labels("./sr"), vec![("src/".to_owned(), true)]);
        assert_eq!(
            labels("src/lib/"),
            vec![("mod.rs".to_owned(), false), ("util.rs".to_owned(), false)]
        );
        assert_eq!(labels("src/m"), vec![("main.rs".to_owned(), false)]);
        // Not a path fragment (no slash): nothing, the word source takes over instead.
        assert_eq!(labels("src"), Vec::<(String, bool)>::new());
    }

    #[test]
    fn path_entries_cap_the_result() {
        let files: Vec<String> = (0..50).map(|n| format!("src/file{n}.txt")).collect();
        assert_eq!(path_entries(&files, "src/", 10).len(), 10);
    }

    #[test]
    fn bold_ranges_are_utf16_code_unit_offsets() {
        // `é` is one UTF-16 code unit but two UTF-8 bytes; the frontend slices the label by
        // UTF-16 units, so byte offsets would bold the wrong character.
        let ranges = |label: &str, query: &str| {
            let (_, positions) = score_label(label, &FuzzyQuery::new(query)).unwrap();
            merge_positions(&positions)
        };
        assert_eq!(ranges("résumé.md", "s"), vec![(2, 3)]);
        assert_eq!(ranges("résumé.md", "su"), vec![(2, 4)]);
        assert_eq!(ranges("résumé.md", "sm"), vec![(2, 3), (4, 5)]);
    }

    #[test]
    fn matching_folds_case_for_non_ascii_letters() {
        // `Échange.ts` must match `éch`, as the TS fallback's Unicode-aware toLowerCase does.
        assert!(score("src/Échange.ts", "éch").is_some());
        let (_, positions) = score_label("Échange.ts", &FuzzyQuery::new("éch")).unwrap();
        assert_eq!(merge_positions(&positions), vec![(0, 3)]);
    }

    #[test]
    fn an_empty_query_lists_the_first_files_as_walked() {
        let files: Vec<String> = (0..10).map(|n| format!("src/f{n}.rs")).collect();
        let hits = fuzzy_hits(&files, "", 3);
        assert_eq!(
            hits.iter().map(|h| h.path.as_str()).collect::<Vec<_>>(),
            ["src/f0.rs", "src/f1.rs", "src/f2.rs"]
        );
        assert!(hits.iter().all(|h| h.ranges.is_empty()));
    }

    #[test]
    fn a_query_ranks_and_truncates() {
        let files = vec![
            "src/main.rs".to_owned(),
            "src/perm-mangle.rs".to_owned(),
            "src/ma/other.txt".to_owned(),
            "src/zzz.rs".to_owned(),
        ];
        let hits = fuzzy_hits(&files, "ma", 2);
        assert_eq!(hits.len(), 2);
        // The prefix tier wins, the label tier follows; the unmatching file is absent.
        assert_eq!(hits[0].path, "src/main.rs");
        assert_eq!(hits[1].path, "src/perm-mangle.rs");
        assert!(!hits[0].ranges.is_empty(), "label hits carry bold ranges");
    }

    #[test]
    fn equal_scores_break_by_shorter_then_lexicographic_path() {
        // The TS fallback (`compareFileMatches` in fuzzy.ts) breaks score ties by the
        // shorter path, then the lexicographically smaller one; the backend answers the
        // same order, never the walk order.
        let files = vec![
            "src/beta/ma.txt".to_owned(), // longer path: trails
            "src/b/ma.txt".to_owned(),    // same length as a/, sorts after it
            "src/a/ma.txt".to_owned(),    // shortest: leads
        ];
        let hits = fuzzy_hits(&files, "ma", 10);
        assert_eq!(
            hits.iter().map(|h| h.path.as_str()).collect::<Vec<_>>(),
            ["src/a/ma.txt", "src/b/ma.txt", "src/beta/ma.txt"]
        );
    }

    #[test]
    fn a_path_tier_hit_highlights_the_basenames_characters() {
        // The TS fallback bolds the path match's characters that land inside the basename
        // (`fuzzy.ts`'s path branch); the backend mirrors it, so the picker's bolding is
        // identical whichever scorer answered.
        let hits = fuzzy_hits(&["src/ma/other.txt".to_owned()], "mao", 10);
        assert_eq!(hits.len(), 1);
        // m/a match in the path's `ma/` directory segment, the o inside `other.txt`:
        // only the basename character is bolded, at label offset 0.
        assert_eq!(hits[0].ranges, vec![(0, 1)]);
    }
}
