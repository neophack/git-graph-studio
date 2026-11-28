//! The `ggs://` page-serving core: a file of an installed package answered over plain
//! `http` types (the app's protocol adapter hands them to tauri unchanged — tauri's
//! `tauri::http` is this same crate), the boot-script composition into every HTML page,
//! and the retired-version fallback that keeps a living page's assets answerable.

use std::borrow::Cow;
use std::path::Path;

use ggs_base::fsx::percent_decode;

use crate::store::list_installed;

/// Serve one `ggs://` request over an explicit extensions home: a file of an installed
/// package, as the extension pages' iframes load them. URL shape
/// `/{id}-{version}/{path}`; the package segment and the path are both confined (no
/// `..`), the root is the home the caller resolved. An HTML page is composed with the
/// page bootstrap (`page_boot.js`) — the host environment joins the extension's own
/// document, never a copy of it.
pub fn serve_ext_asset_from(home: &Path, uri_path: &str) -> http::Response<Vec<u8>> {
    let requested = uri_path.trim_start_matches('/').to_owned();
    let decoded = percent_decode(&requested);
    let mut segments = decoded.split(['/', '\\']).filter(|s| !s.is_empty());
    let Some(package) = segments.next() else {
        return ext_not_found(&requested);
    };
    let rel: Vec<&str> = segments.collect();
    if package.contains("..") || rel.is_empty() || rel.iter().any(|segment| segment.contains(".."))
    {
        return ext_not_found(&requested);
    }
    let file = home.join(package).join(rel.join("/"));
    // A retired version's directory is gone while one of its pages lives on: another app
    // instance (or this one's boot pass) upgraded the package in this shared store, and a
    // page activated before the upgrade still composes its asset URLs out of the old
    // directory name. The package's current install answers for its retired one — the page
    // keeps its assets instead of breaking on every image — and an id nothing installed
    // stays a 404. The HTML composition applies to the fallback too, so a reloaded page
    // even re-points its own URLs at the living directory.
    let serving = match std::fs::read(&file) {
        Ok(bytes) => (file, bytes),
        Err(_) => {
            let Some(current) = current_install_dir(home, package) else {
                return ext_not_found(&requested);
            };
            let current_file = home.join(&current).join(rel.join("/"));
            match std::fs::read(&current_file) {
                Ok(bytes) => (current_file, bytes),
                Err(_) => return ext_not_found(&requested),
            }
        }
    };
    let (serving_path, bytes) = serving;
    let is_page = serving_path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm"));
    let content = if is_page {
        compose_page(&String::from_utf8_lossy(&bytes)).into_bytes()
    } else {
        strip_missing_sourcemap_urls(&serving_path, bytes)
    };
    http::Response::builder()
        .header(http::header::CONTENT_TYPE, content_type(&serving_path))
        // Content-Length is load-bearing on WebView2: a custom-scheme response without it
        // leaves the loader waiting for a stream end that never comes, and a multi-megabyte
        // bundle (claude-code's 5.4 MB webview/index.js) never finishes loading — the page
        // stays blank forever (a cold cache makes it deterministic; a warm one masked it).
        .header(http::header::CONTENT_LENGTH, content.len())
        // The pages are static per installed version; caching shaves the re-fetch of a
        // multi-megabyte bundle off every newly opened webview.
        .header(http::header::CACHE_CONTROL, "max-age=3600")
        // The webview pages load these as type=module scripts (and fetch() their data) -
        // module scripts are CORS-checked even same-site, so the response must carry the
        // allow-origin header or the browser blocks the load and the page mounts nothing
        // (the blank-webview failure mode).
        .header(http::header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .body(content)
        .expect("a response with a valid header value")
}

pub fn ext_not_found(requested: &str) -> http::Response<Vec<u8>> {
    let body = format!("no such extension asset: {requested}").into_bytes();
    http::Response::builder()
        .status(http::StatusCode::NOT_FOUND)
        .header(
            http::header::CONTENT_TYPE,
            "text/plain; charset=utf-8",
        )
        .header(http::header::CONTENT_LENGTH, body.len())
        // The 404 must carry the same allow-origin as a served file: the host's page-bundle
        // prewarm fetches `webview/index.js` of every activation cross-origin, a package
        // without one answers here, and a 404 without the header is unreadable cross-origin -
        // the fetch dies as a CORS violation instead of resolving, one console error per
        // installed package that ships no page bundle (the prewarm's own contract is that a
        // 404 is the silent "this package ships none" case).
        .header(http::header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .body(body)
        .expect("a response with a valid header value")
}

/// The directory name of the package's current install, when `requested` names a retired
/// version of an installed package (`{id}-{version}` matched against the manifests' real
/// ids, never by splitting the name: an id that is another's prefix must not steal its
/// requests — the longest matching id wins). None when nothing installed carries the id.
fn current_install_dir(home: &Path, requested: &str) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    for info in list_installed(home).ok()? {
        let prefix = format!("{}-", info.id);
        if requested
            .strip_prefix(&prefix)
            .is_some_and(|tail| !tail.is_empty())
            && best.as_ref().is_none_or(|(len, _)| info.id.len() > *len)
        {
            best = Some((info.id.len(), format!("{}-{}", info.id, info.version)));
        }
    }
    best.map(|(_, dir)| dir)
}

/// Serve a workspace or storage file requested via `webview.asWebviewUri(...)` under the
/// reserved `/__workspace__/<encoded-path>` route on the `ggs://` protocol. Every path is
/// strictly confined to `roots` (`confine_to_roots`), so webviews can fetch workspace
/// documents (PDF, DOCX, XLSX, PPTX, fonts, Markdown images, etc.) without escaping the
/// open folders or extension storage.
pub fn serve_workspace_asset(roots: &[String], uri_path: &str) -> http::Response<Vec<u8>> {
    let trimmed = uri_path.trim_start_matches('/');
    let Some(raw_target) = trimmed.strip_prefix("__workspace__/") else {
        return ext_not_found(trimmed);
    };
    let mut decoded = percent_decode(raw_target);
    let is_win_drive = decoded.as_bytes().get(1) == Some(&b':')
        && decoded.as_bytes().first().is_some_and(u8::is_ascii_alphabetic);
    if !is_win_drive && !decoded.starts_with('/') && !decoded.starts_with('\\') {
        decoded.insert(0, '/');
    }
    let Ok(resolved) = crate::fsapi::confine_to_roots(roots, &decoded) else {
        return ext_not_found(trimmed);
    };
    let Ok(bytes) = std::fs::read(&resolved) else {
        return ext_not_found(trimmed);
    };
    http::Response::builder()
        .header(http::header::CONTENT_TYPE, content_type(&resolved))
        .header(http::header::CONTENT_LENGTH, bytes.len())
        .header(http::header::CACHE_CONTROL, "no-cache")
        .header(http::header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .body(bytes)
        .expect("a response with a valid header value")
}

pub fn content_type(file: &Path) -> &'static str {
    let Some(ext) = file.extension().and_then(|e| e.to_str()) else {
        return "application/octet-stream";
    };
    match ext.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "xml" => "application/xml; charset=utf-8",
        "txt" | "md" | "markdown" | "csv" | "tsv" => "text/plain; charset=utf-8",
        "pdf" => "application/pdf",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "jpg" | "jpeg" => "image/jpeg",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "tif" | "tiff" => "image/tiff",
        "heic" | "heif" => "image/heic",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "epub" => "application/epub+zip",
        "zip" => "application/zip",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
}

/// Prepend the page bootstrap to the document: as the FIRST script of `<head>` when there is
/// one (a page's own top-level scripts call `acquireGgsApi()` the moment they parse — the
/// authored view shells load their bridge before anything else), else right after the
/// `<html>` tag (a script before the doctype would force quirks mode), else at the very start.
pub fn compose_page(html: &str) -> String {
    let cleaned = strip_viewport_interactive_widget(html);
    let html = cleaned.as_ref();
    let boot = format!("<script>\n{}\n</script>\n", include_str!("page_boot.js"));
    for marker in ["<head>", "<HEAD>"] {
        if let Some(at) = html.find(marker) {
            let end = at + marker.len();
            return format!("{}{}{}", &html[..end], boot, &html[end..]);
        }
    }
    if let Some(at) = html.find("<html") {
        let end = html[at..]
            .find('>')
            .map(|offset| at + offset + 1)
            .unwrap_or(html.len());
        return format!("{}{}{}", &html[..end], boot, &html[end..]);
    }
    format!("{}{}", boot, html)
}

/// Remove the Chromium-only `interactive-widget=...` token from `<meta name="viewport">`
/// tags so WebKit/WKWebView does not log `Viewport argument key "interactive-widget" not
/// recognized and ignored.` on desktop extension webviews.
pub(crate) fn strip_viewport_interactive_widget(html: &str) -> Cow<'_, str> {
    if !html
        .as_bytes()
        .windows(b"interactive-widget".len())
        .any(|w| w.eq_ignore_ascii_case(b"interactive-widget"))
    {
        return Cow::Borrowed(html);
    }
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len());
    let mut last = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && i + 5 <= bytes.len()
            && bytes[i + 1..i + 5].eq_ignore_ascii_case(b"meta")
            && bytes
                .get(i + 5)
                .is_some_and(|b| b.is_ascii_whitespace() || *b == b'/' || *b == b'>')
        {
            let tag_start = i;
            let mut j = i + 5;
            let mut quote: Option<u8> = None;
            while j < bytes.len() {
                let b = bytes[j];
                if let Some(q) = quote {
                    if b == q {
                        quote = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'>' {
                    j += 1;
                    break;
                }
                j += 1;
            }
            let tag = &html[tag_start..j];
            if let Some(rewritten) = sanitize_viewport_meta_tag(tag) {
                out.push_str(&html[last..tag_start]);
                out.push_str(&rewritten);
                last = j;
            }
            i = j;
        } else {
            i += 1;
        }
    }
    if last == 0 {
        return Cow::Borrowed(html);
    }
    out.push_str(&html[last..]);
    Cow::Owned(out)
}

fn sanitize_viewport_meta_tag(tag: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    if !lower.contains("viewport") || !lower.contains("interactive-widget") {
        return None;
    }
    // Locate `content="..."` or `content='...'` inside the `<meta ...>` tag.
    let bytes = tag.as_bytes();
    let mut pos = 5; // after "<meta"
    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() || bytes[pos] == b'>' || bytes[pos] == b'/' {
            break;
        }
        let attr_start = pos;
        while pos < bytes.len()
            && !bytes[pos].is_ascii_whitespace()
            && bytes[pos] != b'='
            && bytes[pos] != b'>'
            && bytes[pos] != b'/'
        {
            pos += 1;
        }
        let attr_name = &tag[attr_start..pos];
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() || bytes[pos] != b'=' {
            continue;
        }
        pos += 1; // skip '='
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let (val_start, val_end) = if bytes[pos] == b'"' || bytes[pos] == b'\'' {
            let q = bytes[pos];
            pos += 1;
            let start = pos;
            while pos < bytes.len() && bytes[pos] != q {
                pos += 1;
            }
            let end = pos;
            if pos < bytes.len() {
                pos += 1;
            }
            (start, end)
        } else {
            let start = pos;
            while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() && bytes[pos] != b'>' {
                pos += 1;
            }
            (start, pos)
        };
        if attr_name.eq_ignore_ascii_case("content") {
            let val = &tag[val_start..val_end];
            if !val
                .as_bytes()
                .windows(b"interactive-widget".len())
                .any(|w| w.eq_ignore_ascii_case(b"interactive-widget"))
            {
                return None;
            }
            let kept: Vec<&str> = val
                .split(',')
                .map(str::trim)
                .filter(|part| {
                    if part.is_empty() {
                        return false;
                    }
                    let key = part.split('=').next().unwrap_or("").trim();
                    !key.eq_ignore_ascii_case("interactive-widget")
                })
                .collect();
            let mut rebuilt = String::with_capacity(tag.len());
            rebuilt.push_str(&tag[..val_start]);
            rebuilt.push_str(&kept.join(", "));
            rebuilt.push_str(&tag[val_end..]);
            return Some(rebuilt);
        }
    }
    None
}

/// Strip `//# sourceMappingURL=...` and `/*# sourceMappingURL=... */` directives from served
/// extension JS/CSS assets when the referenced map file is not shipped in the extension
/// directory, preventing spurious WebKit/DevTools `Source Map loading errors`.
fn strip_missing_sourcemap_urls(file: &Path, bytes: Vec<u8>) -> Vec<u8> {
    let is_script_or_style = file.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
        ext.eq_ignore_ascii_case("js")
            || ext.eq_ignore_ascii_case("mjs")
            || ext.eq_ignore_ascii_case("cjs")
            || ext.eq_ignore_ascii_case("css")
    });
    if !is_script_or_style
        || !bytes
            .windows(b"sourceMappingURL=".len())
            .any(|w| w == b"sourceMappingURL=")
    {
        return bytes;
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(err) => return err.into_bytes(),
    };
    let parent = file.parent();
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let leading_trimmed = trimmed.trim_start_matches([' ', '\t']);
        if let Some(rest) = leading_trimmed
            .strip_prefix("//# sourceMappingURL=")
            .or_else(|| leading_trimmed.strip_prefix("//@ sourceMappingURL="))
        {
            let target = rest.trim();
            if !target.is_empty()
                && !target.contains([' ', '\t', '"', '\''])
                && !sourcemap_target_exists(parent, target)
            {
                changed = true;
                continue;
            }
        } else if let Some(cleaned_line) = strip_missing_block_sourcemap(line, parent) {
            changed = true;
            out.push_str(&cleaned_line);
            continue;
        }
        out.push_str(line);
    }
    if changed {
        out.into_bytes()
    } else {
        text.into_bytes()
    }
}

fn strip_missing_block_sourcemap(line: &str, parent: Option<&Path>) -> Option<String> {
    let marker = if let Some(pos) = line.rfind("/*# sourceMappingURL=") {
        (pos, "/*# sourceMappingURL=".len())
    } else {
        let pos = line.rfind("/*@ sourceMappingURL=")?;
        (pos, "/*@ sourceMappingURL=".len())
    };
    let after_prefix = &line[marker.0 + marker.1..];
    let close_rel = after_prefix.find("*/")?;
    let target = after_prefix[..close_rel].trim();
    let after_close = &after_prefix[close_rel + 2..];
    if target.is_empty()
        || target.contains([' ', '\t', '"', '\''])
        || !after_close.trim().is_empty()
        || sourcemap_target_exists(parent, target)
    {
        return None;
    }
    let before = &line[..marker.0];
    if before.trim().is_empty() {
        Some(String::new())
    } else {
        let mut rebuilt = String::with_capacity(before.len() + after_close.len());
        rebuilt.push_str(before.trim_end_matches([' ', '\t']));
        rebuilt.push_str(after_close);
        Some(rebuilt)
    }
}

fn sourcemap_target_exists(parent: Option<&Path>, raw_url: &str) -> bool {
    let trimmed = raw_url.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("data:")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
    {
        return true;
    }
    let path_part = trimmed.split(['?', '#']).next().unwrap_or_default();
    let decoded = percent_decode(path_part);
    if decoded.is_empty() || decoded.contains("..") {
        return false;
    }
    parent.is_some_and(|dir| dir.join(&decoded).is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_viewport_interactive_widget_removes_only_unsupported_key() {
        let html = "<!doctype html><head><meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0, interactive-widget=resizes-content\"></head>";
        assert_eq!(
            strip_viewport_interactive_widget(html),
            "<!doctype html><head><meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\"></head>"
        );
        let single = "<meta content='interactive-widget=overlays-content, width=device-width' name='viewport' />";
        assert_eq!(
            strip_viewport_interactive_widget(single),
            "<meta content='width=device-width' name='viewport' />"
        );
        let unchanged = "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">";
        assert!(matches!(
            strip_viewport_interactive_widget(unchanged),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn serve_ext_asset_strips_missing_sourcemap_and_keeps_present_one() {
        let home = tempfile::tempdir().unwrap();
        let pkg = home.path().join("acme.demo-1.0.0");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(
            pkg.join("bridge.js"),
            "console.log(1);\n//# sourceMappingURL=bridge.sourcemap\n// SIG // end\n",
        )
        .unwrap();
        std::fs::write(
            pkg.join("mapped.js"),
            "console.log(2);\n//# sourceMappingURL=mapped.js.map\n",
        )
        .unwrap();
        std::fs::write(pkg.join("mapped.js.map"), "{}").unwrap();
        std::fs::write(
            pkg.join("style.css"),
            "body{color:red}/*# sourceMappingURL=style.css.map */\n",
        )
        .unwrap();

        let bridge = serve_ext_asset_from(home.path(), "/acme.demo-1.0.0/bridge.js");
        let bridge_body = String::from_utf8(bridge.body().clone()).unwrap();
        assert!(!bridge_body.contains("sourceMappingURL"), "{bridge_body}");
        assert!(bridge_body.contains("console.log(1);"), "{bridge_body}");
        assert!(bridge_body.contains("// SIG // end"), "{bridge_body}");

        let mapped = serve_ext_asset_from(home.path(), "/acme.demo-1.0.0/mapped.js");
        let mapped_body = String::from_utf8(mapped.body().clone()).unwrap();
        assert!(
            mapped_body.contains("//# sourceMappingURL=mapped.js.map"),
            "{mapped_body}"
        );

        let style = serve_ext_asset_from(home.path(), "/acme.demo-1.0.0/style.css");
        let style_body = String::from_utf8(style.body().clone()).unwrap();
        assert!(!style_body.contains("sourceMappingURL"), "{style_body}");
        assert!(style_body.contains("body{color:red}"), "{style_body}");
    }
}
