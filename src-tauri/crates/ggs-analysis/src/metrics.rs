//! The Complexity & Hotspots report (module 17): every function and method with the
//! shape the parser layer measured — cyclomatic complexity, lines, parameters, nesting —
//! ranked by whatever the caller sorts by. The hotspot score (complexity × how many
//! files mention the name) comes from the symbol index's occurrence counts, blended in
//! by the command layer. The big-code-analysis columns (bca.rs) — cognitive complexity,
//! Halstead volume, logical SLOC, the maintainability index — join at report time,
//! re-reading what they measure.

use rayon::prelude::*;
use serde::Serialize;

use super::bca;
use super::{AnalysisData, FileAnalysis};

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MetricRow {
    pub path: String,
    pub name: String,
    pub kind: String,
    pub container: Option<String>,
    pub line: usize,
    /// Whole lines the declaration spans.
    pub lines: usize,
    pub params: usize,
    pub complexity: u32,
    pub nesting: u32,
    /// How many files in the workspace mention the name (the symbol index's occurrence
    /// list; 0 when it has not landed).
    pub refs: usize,
    /// complexity × max(refs, 1) — the hotspot ranking the page opens sorted by.
    pub hotspot: u32,
    /// The big-code-analysis columns, `None` where that engine did not measure (its
    /// grammar is off, the file no longer reads, or the two grammars disagree about
    /// where the declaration starts). See `bca::enrich_file`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cognitive: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub halstead: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lloc: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mi: Option<u32>,
}

/// One file's rows, in line order. The row strings decode out of the analysis's
/// interned table as they are built — the rows themselves are the report's output,
/// never stored in the index.
pub fn rows_for_file(
    data: &AnalysisData,
    file: &FileAnalysis,
    refs_of: &dyn Fn(&str) -> usize,
) -> Vec<MetricRow> {
    file.symbols
        .iter()
        .filter(|symbol| symbol.kind.is_function())
        .map(|symbol| {
            let name = data.name(symbol.name);
            let refs = refs_of(name);
            let complexity = u32::from(symbol.complexity);
            MetricRow {
                path: file.path.clone(),
                name: name.to_owned(),
                kind: symbol.kind.as_str().to_owned(),
                container: (symbol.container != super::model::NONE)
                    .then(|| data.name(symbol.container).to_owned()),
                line: symbol.line as usize,
                lines: symbol.end_line.saturating_sub(symbol.line) as usize + 1,
                params: symbol.params as usize,
                complexity,
                nesting: u32::from(symbol.nesting),
                hotspot: complexity.saturating_mul(refs.max(1) as u32),
                refs,
                cognitive: None,
                halstead: None,
                lloc: None,
                mi: None,
            }
        })
        .collect()
}

/// A slice of files' rows, the big-code-analysis columns enriched outside any lock (a
/// re-read per report, the security scan's rhythm) — the whole-report runner and the
/// streaming build's per-batch hook share it, so a row a streaming page shows mid-build
/// is exactly the row the resident run answers with. Lossy: a non-UTF-8 file's ASCII
/// identifiers survive the decode, so its functions still enrich instead of silently
/// dropping out of the report.
pub fn rows_for_files(
    data: &AnalysisData,
    files: &[FileAnalysis],
    refs_of: &dyn Fn(&str) -> usize,
) -> Vec<MetricRow> {
    let mut files: Vec<(String, Vec<MetricRow>)> = files
        .iter()
        .map(|file| (file.path.clone(), rows_for_file(data, file, refs_of)))
        .collect();
    files.par_iter_mut().for_each(|(path, rows)| {
        let ext = path.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
        if let Ok(bytes) = std::fs::read(std::path::Path::new(data.root()).join(path.as_str())) {
            let text = String::from_utf8_lossy(&bytes);
            bca::enrich_file(ext, &text, rows);
        }
    });
    files
        .into_iter()
        .flat_map(|(_, rows)| rows)
        .collect()
}

/// Every function and method in the workspace, in path-then-line order, as the
/// index measured them (no big-code-analysis columns — see [`enriched_rows`]).
pub fn metric_rows(data: &AnalysisData, refs_of: &dyn Fn(&str) -> usize) -> Vec<MetricRow> {
    data.files()
        .iter()
        .flat_map(|file| rows_for_file(data, file, refs_of))
        .collect()
}

/// The rows with the big-code-analysis columns filled in: each file is re-read
/// and measured by the fork's engine (a report run, not the index's hot path —
/// the security scan's precedent). Files that no longer read keep zero columns.
pub fn enriched_rows(
    data: &AnalysisData,
    refs_of: &dyn Fn(&str) -> usize,
    root: &str,
) -> Vec<MetricRow> {
    let mut rows = Vec::new();
    for file in data.files() {
        let mut part = rows_for_file(data, file, refs_of);
        let ext = file.path.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
        if let Ok(text) = std::fs::read_to_string(std::path::Path::new(root).join(&file.path)) {
            bca::enrich_file(ext, &text, &mut part);
        }
        rows.append(&mut part);
    }
    rows
}

/// Threshold and scope filter for code metrics reports (min/max bounds per metric,
/// symbol kind, and repo-relative path prefix).
#[derive(serde::Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MetricsFilter {
    pub min_complexity: Option<u32>,
    pub max_complexity: Option<u32>,
    pub min_cognitive: Option<u32>,
    pub max_cognitive: Option<u32>,
    pub min_nesting: Option<u32>,
    pub max_nesting: Option<u32>,
    pub min_lines: Option<usize>,
    pub max_lines: Option<usize>,
    pub min_params: Option<usize>,
    pub max_params: Option<usize>,
    pub min_refs: Option<usize>,
    pub max_refs: Option<usize>,
    pub min_mi: Option<u32>,
    pub max_mi: Option<u32>,
    pub kind: Option<String>,
    pub path_prefix: Option<String>,
}

/// Filter a metrics report against [`MetricsFilter`] thresholds and scope criteria.
pub fn filter_metric_rows(rows: Vec<MetricRow>, filter: &MetricsFilter) -> Vec<MetricRow> {
    rows.into_iter()
        .filter(|r| {
            if filter.min_complexity.is_some_and(|min| r.complexity < min) {
                return false;
            }
            if filter.max_complexity.is_some_and(|max| r.complexity > max) {
                return false;
            }
            if filter
                .min_cognitive
                .is_some_and(|min| r.cognitive.unwrap_or(0) < min)
            {
                return false;
            }
            if filter
                .max_cognitive
                .is_some_and(|max| r.cognitive.unwrap_or(0) > max)
            {
                return false;
            }
            if filter.min_nesting.is_some_and(|min| r.nesting < min) {
                return false;
            }
            if filter.max_nesting.is_some_and(|max| r.nesting > max) {
                return false;
            }
            if filter.min_lines.is_some_and(|min| r.lines < min) {
                return false;
            }
            if filter.max_lines.is_some_and(|max| r.lines > max) {
                return false;
            }
            if filter.min_params.is_some_and(|min| r.params < min) {
                return false;
            }
            if filter.max_params.is_some_and(|max| r.params > max) {
                return false;
            }
            if filter.min_refs.is_some_and(|min| r.refs < min) {
                return false;
            }
            if filter.max_refs.is_some_and(|max| r.refs > max) {
                return false;
            }
            if filter.min_mi.is_some_and(|min| r.mi.unwrap_or(100) < min) {
                return false;
            }
            if filter.max_mi.is_some_and(|max| r.mi.unwrap_or(0) > max) {
                return false;
            }
            if let Some(ref kind) = filter.kind {
                if !kind.is_empty() && !r.kind.eq_ignore_ascii_case(kind) {
                    return false;
                }
            }
            if let Some(ref prefix) = filter.path_prefix {
                if !prefix.is_empty() && !r.path.starts_with(prefix.as_str()) {
                    return false;
                }
            }
            true
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_carry_the_measured_shape() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/m.rs"),
            "pub fn wide(a: u32, b: u32) -> u32 {\n    if a > b { a } else { b }\n}\nstruct T;\nimpl T { fn m(&self) {} }\n",
        )
        .unwrap();
        let data =
            AnalysisData::build(&root.display().to_string(), 4, &|_, _| {}, &|| false).unwrap();
        let file = &data.files()[0];
        let rows = rows_for_file(&data, file, &|name| if name == "wide" { 3 } else { 1 });
        assert_eq!(rows.len(), 2);
        let wide = &rows[0];
        assert_eq!(
            (wide.name.as_str(), wide.params, wide.complexity, wide.lines),
            ("wide", 2, 2, 3)
        );
        assert_eq!(wide.refs, 3);
        assert_eq!(wide.hotspot, 6, "complexity 2 × refs 3");
        let method = &rows[1];
        assert_eq!(method.container.as_deref(), Some("T"));
        assert_eq!(method.refs, 1);
    }

    #[test]
    fn enriched_rows_carry_the_bca_columns() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/m.rs"),
            "pub fn deep(a: u32) -> u32 {\n    if a > 0 { 1 } else { 0 }\n}\n",
        )
        .unwrap();
        let data =
            AnalysisData::build(&root.display().to_string(), 4, &|_, _| {}, &|| false).unwrap();
        let rows = enriched_rows(&data, &|_| 0, &root.display().to_string());
        assert_eq!(rows.len(), 1);
        let deep = &rows[0];
        assert_eq!(deep.cognitive, Some(2), "if 1 + else 1, no nesting");
        assert!(deep.halstead.is_some_and(|h| h > 0));
        assert!(deep.lloc.is_some_and(|l| l > 0));
        assert!(deep.mi.is_some_and(|m| (1..=100).contains(&m)));
        // The plain path stays unmeasured — its callers opt in.
        let plain = metric_rows(&data, &|_| 0);
        assert_eq!(plain[0].cognitive, None);

        // MetricsFilter narrows by complexity and path prefix.
        let filtered = filter_metric_rows(
            rows.clone(),
            &MetricsFilter {
                min_complexity: Some(2),
                path_prefix: Some("src/".to_owned()),
                ..Default::default()
            },
        );
        assert_eq!(filtered.len(), 1);
        let empty = filter_metric_rows(
            rows,
            &MetricsFilter {
                min_complexity: Some(10),
                ..Default::default()
            },
        );
        assert!(empty.is_empty());
    }
}
