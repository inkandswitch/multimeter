//! Fetch a project's pipeline files from its default branch.
//!
//! Pipelines are read from the default branch, never from the commit being
//! built, so a pull request runs the pipeline as merged (as GitHub's
//! `pull_request_target` does). Uses git rather than the GitHub API (which
//! allows 60 anonymous requests an hour): `ls-remote` for the branch's
//! commit, then a shallow, blob-filtered fetch of that commit, reading only
//! `.woodpecker/*.yaml` (or a root `.woodpecker.yaml`). Normalised results
//! are cached per commit.

use std::{
    fmt,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

use thiserror::Error;

use crate::{
    policy::{self, PolicyError},
    ConfigFile,
};

/// At most this many pipeline files per project.
pub const MAX_FILES: usize = 20;

/// At most this many bytes per pipeline file.
pub const MAX_FILE_BYTES: u64 = 64 * 1024;

/// A validated `owner/name`, lower-cased.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RepoName(String);

impl RepoName {
    pub fn parse(full_name: &str) -> Option<Self> {
        let (owner, name) = full_name.split_once('/')?;
        let part_ok = |p: &str| {
            !p.is_empty()
                && p.len() <= 100
                && p != "."
                && p != ".."
                && !p.starts_with('-')
                && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        (part_ok(owner) && part_ok(name)).then(|| Self(full_name.to_ascii_lowercase()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RepoName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A branch name that is safe to put in a refspec.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchName(String);

impl BranchName {
    pub fn parse(name: &str) -> Option<Self> {
        let ok = !name.is_empty()
            && name.len() <= 255
            && !name.starts_with(['-', '/', '.'])
            && !name.ends_with(['/', '.'])
            && !name.ends_with(".lock")
            && !name.contains("..")
            && !name.contains("//")
            && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'));
        ok.then(|| Self(name.to_owned()))
    }
}

impl fmt::Display for BranchName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub struct Fetcher {
    forge: String,
    cache: PathBuf,
    #[cfg(test)]
    allow_file_protocol: bool,
}

impl Fetcher {
    pub fn new(forge: impl Into<String>, cache: PathBuf) -> Self {
        Self {
            forge: forge.into().trim_end_matches('/').to_owned(),
            cache,
            #[cfg(test)]
            allow_file_protocol: false,
        }
    }

    /// The normalised pipelines on `branch` of `repo`. Any file that breaks
    /// the rules fails the whole lookup: nothing runs rather than part.
    pub fn files(&self, repo: &RepoName, branch: &BranchName) -> Result<Vec<ConfigFile>, FetchError> {
        let url = format!("{}/{}.git", self.forge, repo);
        let commit = self.head_commit(&url, branch)?;

        let cached = self.cache.join(repo.as_str().replace('/', "__")).join(format!("{commit}.json"));
        if let Ok(bytes) = std::fs::read(&cached) {
            if let Ok(files) = serde_json::from_slice(&bytes) {
                return Ok(files);
            }
        }

        let work = Scratch::new(&self.cache)?;
        self.git(Some(work.path()), &["init", "--quiet"])?;
        self.git(Some(work.path()), &["remote", "add", "origin", &url])?;
        self.git(Some(work.path()), &["fetch", "--quiet", "--depth=1", "--filter=blob:none", "origin", &commit])?;

        let mut files = Vec::new();
        for (oid, path) in self.pipeline_blobs(work.path())? {
            let size: u64 = self
                .git(Some(work.path()), &["cat-file", "-s", &oid])?
                .trim()
                .parse()
                .map_err(|_| FetchError::BlobSize(path.clone()))?;
            if size > MAX_FILE_BYTES {
                return Err(FetchError::Policy { file: path, source: PolicyError::TooLarge });
            }
            let yaml = self.git(Some(work.path()), &["cat-file", "blob", &oid])?;
            let normalised = policy::normalise(&yaml)
                .map_err(|source| FetchError::Policy { file: path.clone(), source })?;
            let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
            files.push(ConfigFile {
                name,
                data: serde_json::to_string(&normalised).expect("serialising JSON values cannot fail"),
            });
        }

        if let Some(dir) = cached.parent() {
            let _ = std::fs::create_dir_all(dir);
            let tmp = cached.with_extension("tmp");
            if std::fs::write(&tmp, serde_json::to_vec(&files).expect("serialisable")).is_ok() {
                let _ = std::fs::rename(&tmp, &cached);
            }
        }
        Ok(files)
    }

    fn head_commit(&self, url: &str, branch: &BranchName) -> Result<String, FetchError> {
        let refname = format!("refs/heads/{}", branch.0);
        let out = self.git(None, &["ls-remote", "--exit-code", url, &refname])?;
        let commit = out.split_whitespace().next().unwrap_or_default().to_owned();
        let is_hex = commit.chars().all(|c| c.is_ascii_hexdigit());
        if is_hex && matches!(commit.len(), 40 | 64) {
            Ok(commit)
        } else {
            Err(FetchError::NoCommit(refname))
        }
    }

    /// `(blob id, path)` of the pipeline files: `.woodpecker/*.y{a,}ml`, or
    /// failing that a root `.woodpecker.y{a,}ml` (Woodpecker's own lookup).
    fn pipeline_blobs(&self, work: &Path) -> Result<Vec<(String, String)>, FetchError> {
        let listing = self.git(
            Some(work),
            &["ls-tree", "-z", "FETCH_HEAD", "--", ".woodpecker/", ".woodpecker.yaml", ".woodpecker.yml"],
        )?;
        let mut in_dir = Vec::new();
        let mut at_root = Vec::new();
        for entry in listing.split('\0').filter(|e| !e.is_empty()) {
            let Some((meta, path)) = entry.split_once('\t') else { continue };
            let mut meta = meta.split(' ');
            let (Some(mode), Some(kind), Some(oid)) = (meta.next(), meta.next(), meta.next()) else { continue };
            if kind != "blob" || !matches!(mode, "100644" | "100755") {
                continue;
            }
            let yaml = path.ends_with(".yaml") || path.ends_with(".yml");
            match path.strip_prefix(".woodpecker/") {
                Some(name) if yaml && !name.contains('/') => in_dir.push((oid.to_owned(), path.to_owned())),
                None if path == ".woodpecker.yaml" || path == ".woodpecker.yml" => {
                    at_root.push((oid.to_owned(), path.to_owned()))
                }
                _ => {}
            }
        }
        let blobs = if in_dir.is_empty() { at_root } else { in_dir };
        if blobs.len() > MAX_FILES {
            return Err(FetchError::TooManyFiles(blobs.len()));
        }
        Ok(blobs)
    }

    fn git(&self, dir: Option<&Path>, args: &[&str]) -> Result<String, FetchError> {
        let mut cmd = Command::new("git");
        if let Some(dir) = dir {
            cmd.arg("-C").arg(dir);
        }
        // HTTPS only: no file://, ssh:// or ext:: transports from a crafted URL.
        cmd.args(["-c", "protocol.allow=never", "-c", "protocol.https.allow=always"]);
        #[cfg(test)]
        if self.allow_file_protocol {
            cmd.args(["-c", "protocol.file.allow=always"]);
        }
        // Ignore every system/user Git config: only the flags above apply.
        cmd.args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("XDG_CONFIG_HOME", &self.cache)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_HTTP_LOW_SPEED_LIMIT", "1000")
            .env("GIT_HTTP_LOW_SPEED_TIME", "30")
            .env("HOME", &self.cache);
        let out = cmd.output().map_err(FetchError::Spawn)?;
        if !out.status.success() {
            return Err(FetchError::Git {
                command: args[0].to_owned(),
                status: out.status,
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            });
        }
        String::from_utf8(out.stdout).map_err(FetchError::Output)
    }
}

/// A temporary directory under the cache, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(cache: &Path) -> Result<Self, FetchError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = cache.join(format!("work-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).map_err(FetchError::Scratch)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Error)]
pub enum FetchError {
    #[error("could not run git")]
    Spawn(#[source] std::io::Error),

    /// `stderr` is git's message, kept as text for the log.
    #[error("git {command} failed ({status}): {stderr}")]
    Git {
        command: String,
        status: std::process::ExitStatus,
        stderr: String,
    },

    #[error("git printed non-UTF-8 output")]
    Output(#[source] std::string::FromUtf8Error),

    #[error("could not create a scratch directory")]
    Scratch(#[source] std::io::Error),

    #[error("{0}: unexpected blob size")]
    BlobSize(String),

    #[error("no commit for {0}")]
    NoCommit(String),

    #[error("{0} pipeline files (at most {MAX_FILES})")]
    TooManyFiles(usize),

    #[error("{file}: {source}")]
    Policy {
        file: String,
        #[source]
        source: PolicyError,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_names() {
        assert_eq!(RepoName::parse("Automerge/Automerge").map(|r| r.0), Some("automerge/automerge".into()));
        assert!(RepoName::parse("inkandswitch/.github").is_some());
        for bad in ["", "a", "a/", "/b", "a/b/c", "a/..", "-x/y", "a/b c", "a/b?x=1", "a/b#c", "a/b@c"] {
            assert!(RepoName::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn branch_names() {
        for good in ["main", "release/1.0", "feature_x-2"] {
            assert!(BranchName::parse(good).is_some(), "{good}");
        }
        for bad in ["", "-x", "/x", "x/", "a..b", "a//b", "x.lock", "a b", "a:b", "a@{1}", ".hidden", "a~1"] {
            assert!(BranchName::parse(bad).is_none(), "{bad}");
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "init.defaultBranch=main"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", dir)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    }

    /// A local repo with the given files committed on `main`, plus a fetcher
    /// pointed at it over file:// (tests only).
    fn fixture(files: &[(&str, &str)]) -> (PathBuf, Fetcher) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!("mm-ext-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&root);
        let repo = root.join("forge/owner/project.git");
        std::fs::create_dir_all(&repo).expect("mkdir");
        git(&repo, &["init", "--quiet"]);
        git(&repo, &["config", "uploadpack.allowFilter", "true"]);
        git(&repo, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
        for (path, content) in files {
            let file = repo.join(path);
            std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
            std::fs::write(file, content).expect("write");
        }
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "--quiet", "-m", "fixture"]);

        let mut fetcher = Fetcher::new(format!("file://{}", root.join("forge").display()), root.join("cache"));
        fetcher.allow_file_protocol = true;
        std::fs::create_dir_all(root.join("cache")).expect("mkdir");
        (root, fetcher)
    }

    const OK: &str = "steps:\n  - name: s\n    image: multimeter\n    commands: [x]\n";

    #[test]
    fn reads_the_pipeline_directory() {
        let (_root, fetcher) = fixture(&[
            (".woodpecker/bench.yaml", OK),
            (".woodpecker/notes.txt", "ignored"),
            (".woodpecker.yaml", "ignored when the directory exists"),
            ("src/lib.rs", "fn main() {}"),
        ]);
        let repo = RepoName::parse("owner/project").expect("valid");
        let files = fetcher.files(&repo, &BranchName::parse("main").expect("valid")).expect("fetches");
        assert_eq!(files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["bench.yaml"]);
        assert!(files[0].data.contains("\"lane\":\"bench\""));

        // Second lookup is served from the per-commit cache.
        let again = fetcher.files(&repo, &BranchName::parse("main").expect("valid")).expect("cached");
        assert_eq!(again, files);
    }

    #[test]
    fn falls_back_to_the_root_file() {
        let (_root, fetcher) = fixture(&[(".woodpecker.yml", OK)]);
        let files = fetcher
            .files(&RepoName::parse("owner/project").expect("valid"), &BranchName::parse("main").expect("valid"))
            .expect("fetches");
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn one_bad_file_fails_the_lookup() {
        let bad = "steps:\n  - name: s\n    image: bash\n    commands: [x]\n";
        let (_root, fetcher) = fixture(&[(".woodpecker/a.yaml", OK), (".woodpecker/b.yaml", bad)]);
        let err = fetcher
            .files(&RepoName::parse("owner/project").expect("valid"), &BranchName::parse("main").expect("valid"))
            .expect_err("refused");
        assert!(matches!(err, FetchError::Policy { ref file, .. } if file == ".woodpecker/b.yaml"), "{err}");
    }

    #[test]
    fn unknown_branch_is_an_error() {
        let (_root, fetcher) = fixture(&[(".woodpecker/a.yaml", OK)]);
        let err = fetcher.files(&RepoName::parse("owner/project").expect("valid"), &BranchName::parse("nope").expect("valid"));
        assert!(matches!(err, Err(FetchError::Git { .. })));
    }

    #[test]
    fn only_https_by_default() {
        let (_root, mut fetcher) = fixture(&[(".woodpecker/a.yaml", OK)]);
        fetcher.allow_file_protocol = false;
        let err = fetcher.files(&RepoName::parse("owner/project").expect("valid"), &BranchName::parse("main").expect("valid"));
        assert!(matches!(err, Err(FetchError::Git { .. })));
    }
}
