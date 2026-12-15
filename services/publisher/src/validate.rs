//! Checks a job's results before anything is published. Adapted from
//! Autometer's `sandbox::validate_output`.
//!
//! Everything in the results directory was written by job code, which for a
//! pull request is the PR's own code. Only a fixed set of names is accepted,
//! nothing but plain files and directories, within size limits, and the JSON
//! must parse as benchmark-battery's formats. This guards the publisher and
//! the bucket; it cannot make a hostile PR's own numbers honest.

use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};

use serde::Deserialize;
use thiserror::Error;
use walkdir::WalkDir;

const MAX_ENTRIES: usize = 1_000;
const MAX_DEPTH: usize = 16;
const MAX_FILE_BYTES: u64 = 64 << 20;
const MAX_TOTAL_BYTES: u64 = 256 << 20;
const MAX_JSON_BYTES: u64 = 16 << 20;
const MAX_RESULT_BYTES: u64 = 64 << 10;
const MAX_SUMMARY_CHARS: usize = 500;

/// Top-level names a job may write (see pipelines/automerge-bench.sh).
const ALLOWED: &[&str] = &[
    "after-report",
    "after.json",
    "before-report",
    "before.json",
    "benchmark.log",
    "comparison-all.md",
    "comparison.json",
    "comparison.md",
    "report",
    "result.json",
];

/// What the job says happened, once its output has passed the checks.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Succeeded {
        /// From comparison.json: reported by the job, so labels only.
        base: Commit,
        head: Commit,
        /// Benchmarks `compare` flagged slower (for notifications).
        slower: usize,
    },

    Failed {
        summary: String,
    },
}

/// A full 40-character hex SHA-1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit(String);

impl Commit {
    pub fn parse(s: &str) -> Option<Self> {
        (s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| Self(s.to_ascii_lowercase()))
    }

    pub fn short(&self) -> &str {
        &self.0[..12]
    }
}

pub fn results(root: &Path) -> Result<Outcome, Rejected> {
    walk(root)?;

    let manifest: Manifest = read_json(&root.join("result.json"), MAX_RESULT_BYTES)?;
    if manifest.schema_version != 1 {
        return Err(Rejected::Manifest);
    }

    match manifest.status {
        Status::Failed => Ok(Outcome::Failed {
            summary: manifest
                .error_summary
                .unwrap_or_else(|| "the job reported a failure".into())
                .chars()
                .filter(|c| !c.is_control() || *c == '\n')
                .take(MAX_SUMMARY_CHARS)
                .collect(),
        }),

        Status::Succeeded => {
            for name in ["benchmark.log", "comparison.md"] {
                regular_file(&root.join(name))?;
            }
            for name in ["before.json", "after.json"] {
                let doc: BenchmarkDocument = read_json(&root.join(name), MAX_JSON_BYTES)?;
                if doc.schema != 2 || doc.suite != "benchmark-battery" || Commit::parse(&doc.commit).is_none() {
                    return Err(Rejected::Format(name));
                }
            }
            let comparison: ComparisonDocument = read_json(&root.join("comparison.json"), MAX_JSON_BYTES)?;
            let slower = comparison.entries.iter().filter(|e| e.status == "slower").count();
            match (Commit::parse(&comparison.before_commit), Commit::parse(&comparison.after_commit)) {
                (Some(base), Some(head)) => Ok(Outcome::Succeeded { base, head, slower }),
                _ => Err(Rejected::Format("comparison.json")),
            }
        }
    }
}

fn walk(root: &Path) -> Result<(), Rejected> {
    let (mut count, mut total) = (0usize, 0u64);
    for entry in WalkDir::new(root).follow_links(false).max_depth(MAX_DEPTH) {
        let entry = entry.map_err(Rejected::Walk)?;
        if entry.path() == root {
            continue;
        }
        let relative = entry.path().strip_prefix(root).expect("walkdir stays under its root");
        let top = match relative.components().next() {
            Some(Component::Normal(name)) => name.to_str(),
            _ => None,
        };
        if !top.is_some_and(|top| ALLOWED.contains(&top)) {
            return Err(Rejected::Unexpected(relative.to_owned()));
        }

        count += 1;
        if count > MAX_ENTRIES {
            return Err(Rejected::TooMany);
        }

        let meta = fs::symlink_metadata(entry.path()).map_err(|source| Rejected::Read { path: entry.path().to_owned(), source })?;
        if meta.is_dir() {
            if entry.depth() == MAX_DEPTH {
                return Err(Rejected::TooDeep);
            }
            continue;
        }
        if !meta.is_file() || meta.nlink() != 1 {
            return Err(Rejected::Special(relative.to_owned()));
        }
        if meta.len() > MAX_FILE_BYTES {
            return Err(Rejected::TooLarge(relative.to_owned()));
        }
        total += meta.len();
        if total > MAX_TOTAL_BYTES {
            return Err(Rejected::TooMuch);
        }
    }
    Ok(())
}

fn regular_file(path: &Path) -> Result<(), Rejected> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(()),
        _ => Err(Rejected::Missing(path.file_name().map(PathBuf::from).unwrap_or_default())),
    }
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path, limit: u64) -> Result<T, Rejected> {
    regular_file(path)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("?").to_owned();
    let meta = fs::metadata(path).map_err(|source| Rejected::Read { path: path.to_owned(), source })?;
    if meta.len() > limit {
        return Err(Rejected::TooLarge(name.into()));
    }
    let bytes = fs::read(path).map_err(|source| Rejected::Read { path: path.to_owned(), source })?;
    serde_json::from_slice(&bytes).map_err(|_| Rejected::Json(name))
}

#[derive(Deserialize)]
struct Manifest {
    schema_version: u32,
    status: Status,
    error_summary: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Succeeded,
    Failed,
}

#[derive(Deserialize)]
struct BenchmarkDocument {
    schema: u64,
    suite: String,
    commit: String,
    #[allow(dead_code)] // required: part of the format check
    results: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct ComparisonDocument {
    before_commit: String,
    after_commit: String,
    entries: Vec<ComparisonEntry>,
}

#[derive(Deserialize)]
struct ComparisonEntry {
    status: String,
}

/// Why a job's results were refused. Shown in the PR comment, so it names
/// what was wrong without echoing file contents.
#[derive(Debug, Error)]
pub enum Rejected {
    #[error("unexpected path {0}")]
    Unexpected(PathBuf),

    #[error("{0} is not a plain file")]
    Special(PathBuf),

    #[error("missing {0}")]
    Missing(PathBuf),

    #[error("{0} is too large")]
    TooLarge(PathBuf),

    #[error("more than {MAX_ENTRIES} files")]
    TooMany,

    #[error("more than {} MiB in total", MAX_TOTAL_BYTES >> 20)]
    TooMuch,

    #[error("directories nested too deeply")]
    TooDeep,

    #[error("result.json is not a supported result manifest")]
    Manifest,

    #[error("{0} is not valid JSON of the expected shape")]
    Json(String),

    #[error("{0} is not a supported benchmark-battery document")]
    Format(&'static str),

    #[error("could not read the results")]
    Walk(#[source] walkdir::Error),

    #[error("could not read {}", path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA_A: &str = "75aac8a069afac57c78cb471ab6c6df0ab5f57aa";
    const SHA_B: &str = "0123456789abcdef0123456789abcdef01234567";

    fn succeeded(dir: &Path) {
        fs::write(dir.join("result.json"), r#"{"schema_version":1,"status":"succeeded","error_summary":null}"#).unwrap();
        fs::write(dir.join("benchmark.log"), "log").unwrap();
        fs::write(dir.join("comparison.md"), "table").unwrap();
        for (name, sha) in [("before.json", SHA_A), ("after.json", SHA_B)] {
            fs::write(
                dir.join(name),
                format!(r#"{{"schema":2,"suite":"benchmark-battery","commit":"{sha}","results":[]}}"#),
            )
            .unwrap();
        }
        fs::write(
            dir.join("comparison.json"),
            format!(
                r#"{{"before_commit":"{SHA_A}","after_commit":"{SHA_B}","entries":[{{"status":"slower"}},{{"status":"noise"}}]}}"#
            ),
        )
        .unwrap();
        fs::create_dir_all(dir.join("report/series")).unwrap();
        fs::write(dir.join("report/series/a.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    }

    #[test]
    fn accepts_a_complete_run() {
        let dir = tempfile::tempdir().unwrap();
        succeeded(dir.path());
        assert_eq!(
            results(dir.path()).unwrap(),
            Outcome::Succeeded { base: Commit::parse(SHA_A).unwrap(), head: Commit::parse(SHA_B).unwrap(), slower: 1 }
        );
    }

    #[test]
    fn reports_a_failed_run_without_control_characters() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("result.json"),
            r#"{"schema_version":1,"status":"failed","error_summary":"build failed\u001b[31m"}"#,
        )
        .unwrap();
        assert_eq!(results(dir.path()).unwrap(), Outcome::Failed { summary: "build failed[31m".into() });
    }

    #[test]
    fn refuses_links_special_files_and_unknown_names() {
        for setup in [
            |d: &Path| std::os::unix::fs::symlink("/etc/passwd", d.join("report/evil")).unwrap(),
            |d: &Path| fs::write(d.join("index.html"), "<script>").unwrap(),
            |d: &Path| fs::hard_link(d.join("benchmark.log"), d.join("report/linked")).unwrap(),
        ] {
            let dir = tempfile::tempdir().unwrap();
            succeeded(dir.path());
            setup(dir.path());
            assert!(results(dir.path()).is_err());
        }
    }

    #[test]
    fn refuses_malformed_documents() {
        let dir = tempfile::tempdir().unwrap();
        succeeded(dir.path());
        fs::write(dir.path().join("after.json"), r#"{"schema":2,"suite":"benchmark-battery","commit":"main","results":[]}"#)
            .unwrap();
        assert!(matches!(results(dir.path()), Err(Rejected::Format("after.json"))));
    }
}
