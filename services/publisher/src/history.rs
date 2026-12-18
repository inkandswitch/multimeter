//! Change over time: every successful scheduled run (`nightly`) adds a point
//! per benchmark, and a trend page shows each benchmark's history.
//!
//! The points live on the host (`<state>/history/<repo>/<workflow>.json`),
//! taken from results that already passed [`crate::validate`]. The page is
//! generated here, like the run reports: benchmark names are escaped, and the
//! graphs are SVG drawn by the publisher.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// Points kept per workflow (about a year of nights).
const KEEP: usize = 400;

/// Points drawn per graph.
const DRAWN: usize = 90;

/// A change is highlighted from here (the noise bar, README § The noise bar).
const HIGHLIGHT_PERCENT: f64 = 5.0;

const MAX_NAME: usize = 200;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Night {
    pub commit: String,
    /// Unix seconds.
    pub time: i64,
    pub pipeline: i64,
    /// The run's report, if uploaded.
    pub report: Option<String>,
    /// Benchmark (and metric) → measured value.
    pub values: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Value {
    pub unit: String,
    pub value: u64,
}

/// The figures of one run, from its (validated) `after.json`: the median of
/// sampled benchmarks, the total of series, peak and steady memory.
pub fn values(after_json: &Path) -> io::Result<BTreeMap<String, Value>> {
    let run: Run = serde_json::from_slice(&fs::read(after_json)?).map_err(io::Error::other)?;
    let mut out = BTreeMap::new();
    for result in run.results {
        let mut put = |name: String, unit: String, value: u64| {
            if name.len() <= MAX_NAME {
                out.insert(name, Value { unit, value });
            }
        };
        match result {
            Result_::Sampled { name, unit, median } => put(name, unit, median),
            // The whole run: `ns/step` becomes `ns`.
            Result_::Series { name, unit, summary } => {
                let total = unit.split_once('/').map_or(unit.as_str(), |(per, _)| per).to_owned();
                put(name, total, summary.total);
            }

            Result_::Memory { name, peak_bytes, steady_bytes } => {
                put(format!("{name} (peak)"), "bytes".into(), peak_bytes);
                put(format!("{name} (steady)"), "bytes".into(), steady_bytes);
            }
            Result_::Other => {}
        }
    }
    Ok(out)
}

pub struct History {
    path: PathBuf,
    nights: Vec<Night>,
}

impl History {
    pub fn open(state: &Path, repo: &str, workflow: &str) -> io::Result<Self> {
        let path = state.join(repo.replace('/', "__")).join(format!("{workflow}.json"));
        let nights = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        Ok(Self { path, nights })
    }

    /// Adds (or replaces, for a re-published pipeline) a night and saves.
    pub fn add(&mut self, night: Night) -> io::Result<()> {
        self.nights.retain(|n| n.pipeline != night.pipeline);
        self.nights.push(night);
        self.nights.sort_by_key(|n| n.time);
        let excess = self.nights.len().saturating_sub(KEEP);
        self.nights.drain(..excess);

        fs::create_dir_all(self.path.parent().expect("has a parent"))?;
        let tmp = self.path.with_extension("json.new");
        fs::write(&tmp, serde_json::to_vec(&self.nights).map_err(io::Error::other)?)?;
        fs::rename(tmp, &self.path)
    }

    /// The trend page, plus the data behind it, into `dir`.
    pub fn write_page(&self, dir: &Path, title: &str) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        fs::write(dir.join("index.html"), render(title, &self.nights))?;
        fs::write(dir.join("history.json"), serde_json::to_vec(&self.nights).map_err(io::Error::other)?)
    }
}

fn render(title: &str, nights: &[Night]) -> String {
    let names: BTreeSet<&String> = nights.iter().flat_map(|n| n.values.keys()).collect();
    let latest = nights.last();

    let mut rows = String::new();
    for name in names {
        let series: Vec<(&Night, u64)> = nights
            .iter()
            .filter_map(|n| n.values.get(name).map(|v| (n, v.value)))
            .collect();
        let Some(&(last_night, last)) = series.last() else { continue };
        let unit = &last_night.values[name].unit;
        let previous = series.len().checked_sub(2).map(|i| series[i].1);
        let week = series.len().checked_sub(8).map(|i| series[i].1);
        let stale = latest.is_some_and(|l| l.pipeline != last_night.pipeline);
        let _ = writeln!(
            rows,
            "<tr{}><td><code>{}</code></td><td>{}</td><td class=\"num\">{}</td>{}{}</tr>",
            if stale { " class=\"stale\"" } else { "" },
            escape(name),
            sparkline(&series[series.len().saturating_sub(DRAWN)..], unit),
            format_value(last, unit),
            change_cell(previous, last),
            change_cell(week, last),
        );
    }

    let mut recent = String::new();
    for night in nights.iter().rev().take(10) {
        let commit = escape(night.commit.get(..12).unwrap_or(&night.commit));
        let date = date(night.time);
        match &night.report {
            Some(url) => {
                let _ = write!(recent, "<li>{date} · <a href=\"{}\"><code>{commit}</code></a></li>", escape(url));
            }
            None => {
                let _ = write!(recent, "<li>{date} · <code>{commit}</code></li>");
            }
        }
    }

    let title = escape(title);
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
{CSP}<title>{title}</title><style>{CSS}</style></head>
<body><main><h1>{title}</h1>
<p>One point per run; hover a point for its commit and date. Series benchmarks show the total over all their steps. Changes beyond ±{HIGHLIGHT_PERCENT}% (the noise bar) are highlighted. <a href="history.json">Data</a></p>
<h2>Recent runs</h2><ul>{recent}</ul>
<h2>Benchmarks</h2>
<table><thead><tr><th>benchmark</th><th>trend</th><th>latest</th><th>vs previous</th><th>vs 7 runs ago</th></tr></thead>
<tbody>
{rows}</tbody></table></main></body></html>"#
    )
}

fn sparkline(points: &[(&Night, u64)], unit: &str) -> String {
    let (w, h, pad) = (240.0, 40.0, 4.0);
    // The scale spans at least ±HIGHLIGHT_PERCENT around the middle, so
    // run-to-run noise draws as a nearly flat line and real changes stand out.
    let lowest = points.iter().map(|p| p.1).min().unwrap_or(0) as f64;
    let highest = points.iter().map(|p| p.1).max().unwrap_or(0) as f64;
    let middle = (lowest + highest) / 2.0;
    let half = ((highest - lowest) / 2.0).max(middle * HIGHLIGHT_PERCENT / 100.0).max(0.5);
    let (min, span) = (middle - half, 2.0 * half);
    let x = |i: usize| pad + i as f64 / (points.len().saturating_sub(1).max(1)) as f64 * (w - 2.0 * pad);
    let y = |v: u64| pad + (1.0 - (v as f64 - min) / span) * (h - 2.0 * pad);

    let mut svg = format!(r#"<svg width="{w}" height="{h}" viewBox="0 0 {w} {h}" role="img">"#);
    let line: Vec<String> = points.iter().enumerate().map(|(i, p)| format!("{:.1},{:.1}", x(i), y(p.1))).collect();
    let _ = write!(svg, r##"<polyline points="{}" fill="none" stroke="#0969da" stroke-width="1.5"/>"##, line.join(" "));
    for (i, (night, value)) in points.iter().enumerate() {
        let commit = night.commit.get(..12).unwrap_or(&night.commit);
        let _ = write!(
            svg,
            r##"<circle cx="{:.1}" cy="{:.1}" r="2.5" fill="#0969da"><title>{} · {} · {}</title></circle>"##,
            x(i),
            y(*value),
            date(night.time),
            escape(commit),
            format_value(*value, unit),
        );
    }
    svg.push_str("</svg>");
    svg
}

fn change_cell(before: Option<u64>, now: u64) -> String {
    match before.filter(|b| *b > 0) {
        Some(before) => {
            let change = (now as f64 - before as f64) / before as f64 * 100.0;
            let class = if change >= HIGHLIGHT_PERCENT {
                " slower"
            } else if change <= -HIGHLIGHT_PERCENT {
                " faster"
            } else {
                ""
            };
            format!("<td class=\"num{class}\">{change:+.1}%</td>")
        }
        None => "<td class=\"num\">–</td>".into(),
    }
}

fn format_value(value: u64, unit: &str) -> String {
    let v = value as f64;
    match unit {
        unit if unit == "ns" || unit.starts_with("ns/") => match v {
            v if v >= 1e9 => format!("{:.2} s", v / 1e9),
            v if v >= 1e6 => format!("{:.2} ms", v / 1e6),
            v if v >= 1e3 => format!("{:.2} µs", v / 1e3),
            v => format!("{v:.0} ns"),
        },
        "bytes" => match v {
            v if v >= 1_048_576.0 => format!("{:.1} MiB", v / 1_048_576.0),
            v if v >= 1024.0 => format!("{:.1} KiB", v / 1024.0),
            v => format!("{v:.0} B"),
        },
        other => format!("{value} {}", escape(other)),
    }
}

/// Unix seconds → `YYYY-MM-DD` (UTC).
fn date(time: i64) -> String {
    // Howard Hinnant's civil_from_days.
    let z = time.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

#[derive(Deserialize)]
struct Run {
    results: Vec<Result_>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Result_ {
    Sampled {
        name: String,
        unit: String,
        median: u64,
    },
    Series {
        name: String,
        unit: String,
        summary: SeriesSummary,
    },
    Memory {
        name: String,
        peak_bytes: u64,
        steady_bytes: u64,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct SeriesSummary {
    total: u64,
}

const CSP: &str = r#"<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">"#;

const CSS: &str = "body{margin:0 auto;max-width:1100px;padding:32px;color:#1f2328;font:15px/1.5 system-ui,sans-serif}\
table{border-collapse:collapse;width:100%}th,td{border-bottom:1px solid #d1d9e0;padding:4px 10px;text-align:left}\
td.num{text-align:right;white-space:nowrap}td.slower{color:#cf222e;font-weight:600}td.faster{color:#1a7f37;font-weight:600}\
tr.stale{opacity:.5}code{font-size:85%}";

#[cfg(test)]
mod tests {
    use super::*;

    fn night(pipeline: i64, time: i64, value: u64) -> Night {
        Night {
            commit: format!("{pipeline:040}"),
            time,
            pipeline,
            report: Some("https://bucket.test/r/index.html".into()),
            values: BTreeMap::from([("load/<x>".into(), Value { unit: "ns".into(), value })]),
        }
    }

    #[test]
    fn durations_are_readable() {
        assert_eq!(format_value(11_300_142, "ns/iter"), "11.30 ms");
        assert_eq!(format_value(2_210_000_000, "ns"), "2.21 s");
    }

    #[test]
    fn dates_are_utc_days() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(1_797_105_423), "2026-12-12");
    }

    #[test]
    fn reads_the_figures_of_each_kind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("after.json");
        fs::write(
            &path,
            r#"{"results":[
              {"kind":"sampled","name":"a","unit":"ns","median":725,"group":"g"},
              {"kind":"series","name":"b","unit":"ns/step","summary":{"total":1000},"points":[1]},
              {"kind":"memory","name":"c","peak_bytes":10,"steady_bytes":5},
              {"kind":"not_run","name":"d"}]}"#,
        )
        .unwrap();
        let v = values(&path).unwrap();
        assert_eq!(v["a"].value, 725);
        assert_eq!(v["b"].value, 1000);
        assert_eq!(v["b"].unit, "ns");
        assert_eq!(v["c (peak)"].value, 10);
        assert!(!v.contains_key("d"));
    }

    #[test]
    fn keeps_order_replaces_reruns_and_escapes_names() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = History::open(dir.path(), "automerge/automerge", "nightly").unwrap();
        h.add(night(2, 200, 110)).unwrap();
        h.add(night(1, 100, 100)).unwrap();
        h.add(night(2, 200, 120)).unwrap();
        let h = History::open(dir.path(), "automerge/automerge", "nightly").unwrap();
        assert_eq!(h.nights.iter().map(|n| n.pipeline).collect::<Vec<_>>(), [1, 2]);

        let page = render("T", &h.nights);
        assert!(page.contains("<code>load/&lt;x&gt;</code>"));
        assert!(page.contains(r#"<td class="num slower">+20.0%</td>"#));
        assert!(!page.contains("<x>"));
    }
}
