//! The files uploaded for one run, and its full HTML report. From
//! Autometer's `src/report_html.rs` and `src/published_report.rs` (the
//! published variant only).
//!
//! Upload policy is stricter than Autometer's, which uploads everything under
//! `report/` with a content type guessed from the name: here job code
//! contributes only the fixed top-level files (served as text or JSON) and
//! real PNGs. HTML and SVG on the bucket are always generated here.

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
};

use pulldown_cmark::{html, CowStr, Event, LinkType, Options, Parser, Tag, TagEnd};
use walkdir::WalkDir;

use crate::{graph, validate::Commit};

pub const REPORT: &str = "index.html";

/// Job files copied as they are; uploaded as text or JSON.
const PLAIN: &[&str] = &[
    "after.json",
    "before.json",
    "benchmark.log",
    "comparison-all.md",
    "comparison.json",
    "comparison.md",
    "result.json",
];

/// Every benchmark, noise included (optional: older pipelines don't write it).
const COMPARISON_ALL: &str = "comparison-all.md";

const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

pub struct Header<'a> {
    pub title: &'a str,
    pub base: &'a Commit,
    pub head: &'a Commit,
}

/// Copies what may be published from `results` into `assets`, and writes the
/// report page when there is a comparison (`header`).
pub fn stage(results: &Path, assets: &Path, header: Option<&Header<'_>>) -> io::Result<()> {
    fs::create_dir_all(assets)?;
    for name in PLAIN {
        let from = results.join(name);
        if fs::symlink_metadata(&from).is_ok_and(|m| m.is_file()) {
            fs::copy(&from, assets.join(name))?;
        }
    }

    let report = results.join("report");
    for entry in WalkDir::new(&report).follow_links(false).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file() {
            continue;
        }
        let relative = entry.path().strip_prefix(&report).expect("under report/");
        if safe_png_path(relative) && starts_with(entry.path(), PNG_MAGIC)? {
            let to = assets.join(relative);
            fs::create_dir_all(to.parent().expect("has a parent"))?;
            fs::copy(entry.path(), to)?;
        }
    }

    if let Some(header) = header {
        write_report(results, assets, header)?;
    }
    Ok(())
}

/// Every file under `assets`, with its key relative to it and content type.
pub fn files(assets: &Path) -> io::Result<Vec<(PathBuf, String, &'static str)>> {
    let mut out = Vec::new();
    for entry in WalkDir::new(assets).follow_links(false) {
        let entry = entry.map_err(io::Error::other)?;
        if !entry.file_type().is_file() {
            continue;
        }
        let key = entry
            .path()
            .strip_prefix(assets)
            .expect("under assets/")
            .to_str()
            .ok_or_else(|| io::Error::other("non-UTF-8 asset path"))?
            .to_owned();
        let kind = content_type(&key);
        out.push((entry.path().to_owned(), key, kind));
    }
    Ok(out)
}

fn content_type(key: &str) -> &'static str {
    match key.rsplit_once('.').map(|(_, ext)| ext) {
        Some("html") => "text/html; charset=utf-8",
        Some("json") => "application/json",
        Some("png") => "image/png",
        Some("svg") => "image/svg+xml",
        _ => "text/plain; charset=utf-8",
    }
}

fn safe_png_path(relative: &Path) -> bool {
    relative.to_str().is_some_and(|s| {
        s.ends_with(".png")
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
            && !s.split('/').any(|part| part.is_empty() || part.starts_with('.'))
    })
}

fn starts_with(path: &Path, magic: &[u8]) -> io::Result<bool> {
    use io::Read;
    let mut head = vec![0; magic.len()];
    let n = fs::File::open(path)?.read(&mut head)?;
    Ok(n == magic.len() && head == magic)
}

fn write_report(results: &Path, assets: &Path, header: &Header<'_>) -> io::Result<()> {
    // From the staged copy: `stage` copied it only if it was a regular file.
    let all = assets.join(COMPARISON_ALL);
    let comparison = if all.is_file() {
        fs::read_to_string(all)?
    } else {
        fs::read_to_string(results.join("comparison.md"))?
    };
    let markdown = format!(
        "# {}\n\nBase: `{}`  Head: `{}`\n\n{comparison}",
        header.title,
        header.base.short(),
        header.head.short(),
    );

    let measurements = |name: &str| -> Option<graph::Measurements> {
        serde_json::from_slice(&fs::read(results.join(name)).ok()?).ok()
    };
    let (before, after) = (measurements("before.json"), measurements("after.json"));

    let mut graphs = HashMap::new();
    for url in image_urls(&markdown) {
        if graphs.contains_key(&url) {
            continue;
        }
        let Some(filename) = series_filename(&url) else { continue };
        let svg = before
            .as_ref()
            .zip(after.as_ref())
            .and_then(|(before, after)| graph::render(before, after, filename, true));
        if let Some(svg) = svg {
            // Never a name chosen by job code as a path.
            let relative = format!("report-graphs/{}.svg", graphs.len());
            fs::create_dir_all(assets.join("report-graphs"))?;
            fs::write(assets.join(&relative), svg)?;
            graphs.insert(url, relative);
        }
    }

    fs::write(assets.join(REPORT), render(header.title, &markdown, &graphs))
}

fn parser(markdown: &str) -> Parser<'_> {
    Parser::new_ext(markdown, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH)
}

fn image_urls(markdown: &str) -> impl Iterator<Item = String> + '_ {
    parser(markdown).filter_map(|event| match event {
        Event::Start(Tag::Image { dest_url, .. }) => Some(dest_url.to_string()),
        _ => None,
    })
}

fn series_filename(url: &str) -> Option<&str> {
    let filename = url.strip_prefix("series/")?;
    (!filename.is_empty() && !filename.contains(['/', '\\', '?', '#'])).then_some(filename)
}

/// Image URL to show, and whether to wrap it in a link to the full size.
fn image_url(graphs: &HashMap<String, String>, url: &str) -> (String, bool) {
    let generated = graphs.get(url);
    let raster = series_filename(url).is_some_and(|name| name.ends_with(".png"));
    // Generated SVGs are trusted and scriptless; never link straight to
    // anything else job code produced.
    (generated.cloned().unwrap_or_else(|| url.to_owned()), generated.is_some() || raster)
}

fn render(title: &str, markdown: &str, graphs: &HashMap<String, String>) -> String {
    let mut in_link = false;
    let mut linked_image = false;
    let events = parser(markdown).flat_map(|event| match event {
        Event::Start(Tag::Link { .. }) => {
            in_link = true;
            vec![event]
        }
        Event::End(TagEnd::Link) => {
            in_link = false;
            vec![event]
        }
        Event::Start(Tag::Image { link_type, dest_url, title, id }) => {
            let (url, link) = image_url(graphs, &dest_url);
            let dest_url: CowStr<'_> = url.into();
            linked_image = !in_link && link;
            let mut events = Vec::new();
            if linked_image {
                events.push(Event::Start(Tag::Link {
                    link_type: LinkType::Inline,
                    dest_url: dest_url.clone(),
                    title: "Open full-size graph".into(),
                    id: "".into(),
                }));
            }
            events.push(Event::Start(Tag::Image { link_type, dest_url, title, id }));
            events
        }
        Event::End(TagEnd::Image) if linked_image => {
            linked_image = false;
            vec![event, Event::End(TagEnd::Link)]
        }
        other => vec![other],
    });
    let mut body = String::new();
    html::push_html(&mut body, events);
    // Only the report content is untrusted; the page shell is fixed.
    let body = ammonia::clean(&body);
    let title = escape(title);
    let css = include_str!("report.css");
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
{CSP}<title>{title}</title><style>{css}</style>
</head><body class="published-report"><main><p>Click a graph to open it at full size. Reconstructed SVG graphs remain sharp when zoomed.</p>{body}{DOWNLOADS}</main>
</body></html>"#
    )
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

const CSP: &str = r#"<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src 'self' https:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">"#;
const DOWNLOADS: &str = r#"<p><a href="comparison-all.md">Comparison Markdown</a> · <a href="comparison.json">Comparison JSON</a> · <a href="before.json">Before measurements</a> · <a href="after.json">After measurements</a> · <a href="benchmark.log">Benchmark logs</a></p>"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_only_plain_files_and_real_pngs() {
        let results = tempfile::tempdir().unwrap();
        let assets = tempfile::tempdir().unwrap();
        let r = results.path();
        fs::write(r.join("benchmark.log"), "log").unwrap();
        fs::create_dir_all(r.join("report/series")).unwrap();
        fs::write(r.join("report/series/ok.png"), b"\x89PNG\r\n\x1a\nrest").unwrap();
        fs::write(r.join("report/series/fake.png"), b"<svg onload=alert(1)>").unwrap();
        fs::write(r.join("report/evil.html"), "<script>").unwrap();
        fs::write(r.join("report/series/.hidden.png"), b"\x89PNG\r\n\x1a\n").unwrap();

        stage(r, assets.path(), None).unwrap();
        let mut keys: Vec<_> = files(assets.path()).unwrap().into_iter().map(|(_, k, t)| (k, t)).collect();
        keys.sort();
        assert_eq!(
            keys,
            [("benchmark.log".to_owned(), "text/plain; charset=utf-8"), ("series/ok.png".to_owned(), "image/png")]
        );
    }

    #[test]
    fn report_is_sanitised_and_links_graphs() {
        let html = render(
            "T <b>",
            "| a |\n| - |\n| ![g](series/x.png) |\n\n<script>alert(1)</script>",
            &HashMap::new(),
        );
        assert!(!html.contains("<script>alert"));
        assert!(html.contains(r#"<a href="series/x.png""#));
        assert!(html.contains("<title>T &lt;b&gt;</title>"));
    }

    #[test]
    fn report_lists_every_benchmark_when_the_job_wrote_them() {
        let commit = Commit::parse(&"a".repeat(40)).expect("40 hex digits");
        let header = Header { title: "T", base: &commit, head: &commit };
        let report = |files: &[(&str, &str)]| {
            let results = tempfile::tempdir().unwrap();
            let assets = tempfile::tempdir().unwrap();
            for (name, text) in files {
                fs::write(results.path().join(name), text).unwrap();
            }
            stage(results.path(), assets.path(), Some(&header)).unwrap();
            fs::read_to_string(assets.path().join(REPORT)).unwrap()
        };

        let both = report(&[("comparison.md", "beyond-noise-only"), ("comparison-all.md", "every-benchmark")]);
        assert!(both.contains("every-benchmark") && !both.contains("beyond-noise-only"));

        let old = report(&[("comparison.md", "beyond-noise-only")]);
        assert!(old.contains("beyond-noise-only"));
    }
}
