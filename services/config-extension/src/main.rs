//! Woodpecker config extension for multimeter.
//!
//! Projects keep their pipelines in `.woodpecker/*.yaml`, but Woodpecker
//! never reads them from the commit being built. In exclusive mode it asks
//! this service instead, which:
//!
//! 1. answers only for repos multimeter knows (`repos/<name>.nix`);
//! 2. reads the pipeline files from the repo's **default branch** (so a pull
//!    request runs the pipeline as merged, like GitHub's
//!    `pull_request_target`), see [`fetch`];
//! 3. checks every file against multimeter's rules and hands Woodpecker its
//!    own normalised JSON, see [`policy`].
//!
//! Any refused file fails the request, so nothing runs (fail closed).
//!
//! Protocol (Woodpecker 3.x, `server/services/config/http.go`):
//!
//! ```text
//! POST <endpoint>   {"repo": {"full_name": "owner/name", "default_branch": "main", ...}, ...}
//! 200               {"configs": [{"name": "bench.yaml", "data": "<json>"}]}
//! ```
//!
//! It listens on loopback only. Pipelines are not secret, so requests are not
//! authenticated (Woodpecker's Ed25519 request signature is ignored).

#![forbid(unsafe_code)]

mod fetch;
mod policy;

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    net::SocketAddr,
    path::PathBuf,
    process::ExitCode,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::fetch::{BranchName, Fetcher, RepoName};

/// Largest request body accepted. Woodpecker's requests are a few kilobytes.
const MAX_BODY_BYTES: u64 = 1 << 20;

/// One pipeline file, as Woodpecker expects it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ConfigFile {
    name: String,
    data: String,
}

#[derive(Deserialize)]
struct ConfigRequest {
    repo: RepoRef,
}

#[derive(Deserialize)]
struct RepoRef {
    full_name: String,
    default_branch: String,
}

#[derive(Serialize)]
struct ConfigResponse<'a> {
    configs: &'a [ConfigFile],
}

struct Args {
    listen: SocketAddr,
    repos: PathBuf,
    cache: PathBuf,
    forge: String,
    pipeline_branches: Option<PathBuf>,
}

impl Args {
    fn parse() -> Result<Self, Error> {
        let (mut listen, mut repos, mut cache) = (None, None, None);
        let mut forge = "https://github.com".to_owned();
        let mut pipeline_branches = None;
        let mut args = std::env::args().skip(1);
        while let Some(flag) = args.next() {
            let value = args.next().ok_or(Error::Usage)?;
            match flag.as_str() {
                "--listen" => listen = Some(value.parse().map_err(|_| Error::Usage)?),
                "--repos" => repos = Some(PathBuf::from(value)),
                "--cache" => cache = Some(PathBuf::from(value)),
                "--forge" => forge = value,
                "--pipeline-branches" => pipeline_branches = Some(PathBuf::from(value)),
                _ => return Err(Error::Usage),
            }
        }
        if !forge.starts_with("https://") {
            return Err(Error::Usage);
        }
        Ok(Self {
            listen: listen.ok_or(Error::Usage)?,
            repos: repos.ok_or(Error::Usage)?,
            cache: cache.ok_or(Error::Usage)?,
            forge,
            pipeline_branches,
        })
    }
}

/// The repos multimeter serves pipelines for (a JSON list of `owner/name`).
fn load_repos(path: &PathBuf) -> Result<BTreeSet<RepoName>, Error> {
    let bytes = std::fs::read(path).map_err(|source| Error::Read { path: path.clone(), source })?;
    let names: Vec<String> = serde_json::from_slice(&bytes)?;
    names
        .iter()
        .map(|n| RepoName::parse(n).ok_or_else(|| Error::BadRepo(n.clone())))
        .collect()
}

/// Repos whose pipelines are read from another branch than their default (a
/// JSON object `{"owner/name": "branch"}`): for trying a new pipeline before
/// it is merged. Anyone who can push to that branch decides what runs.
fn load_pipeline_branches(path: &PathBuf) -> Result<BTreeMap<RepoName, BranchName>, Error> {
    let bytes = std::fs::read(path).map_err(|source| Error::Read { path: path.clone(), source })?;
    let entries: BTreeMap<String, String> = serde_json::from_slice(&bytes)?;
    entries
        .iter()
        .map(|(repo, branch)| match (RepoName::parse(repo), BranchName::parse(branch)) {
            (Some(repo), Some(branch)) => Ok((repo, branch)),
            (None, _) => Err(Error::BadRepo(repo.clone())),
            (_, None) => Err(Error::BadBranch(branch.clone())),
        })
        .collect()
}

fn main() -> ExitCode {
    // `--check FILE...`: lint pipeline files against the rules, print the
    // normalised JSON Woodpecker would get, exit non-zero if any is refused.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--check") {
        return check_files(&args[1..]);
    }

    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("multimeter-config-extension: {error}");
            let mut source = std::error::Error::source(&error);
            while let Some(cause) = source {
                eprintln!("  caused by: {cause}");
                source = cause.source();
            }
            ExitCode::FAILURE
        }
    }
}

fn check_files(paths: &[String]) -> ExitCode {
    if paths.is_empty() {
        eprintln!("usage: multimeter-config-extension --check <pipeline.yaml>...");
        return ExitCode::FAILURE;
    }
    let mut ok = true;
    for path in paths {
        let result = std::fs::read_to_string(path)
            .map_err(CheckError::Read)
            .and_then(|yaml| policy::normalise(&yaml).map_err(CheckError::Policy));
        match result {
            Ok(json) => println!("{path}: ok\n{json}"),
            Err(error) => {
                println!("{path}: refused: {error}");
                ok = false;
            }
        }
    }
    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn run() -> Result<(), Error> {
    let args = Args::parse()?;
    if !args.listen.ip().is_loopback() {
        return Err(Error::NotLoopback(args.listen));
    }

    let repos = load_repos(&args.repos)?;
    let branches = match &args.pipeline_branches {
        Some(path) => load_pipeline_branches(path)?,
        None => BTreeMap::new(),
    };
    for (repo, branch) in &branches {
        eprintln!("{repo}: pipelines from branch {branch}, not the default branch");
    }
    // Cached pipelines passed the rules of the binary that wrote them; a new
    // binary may have stricter ones.
    clear(&args.cache).map_err(|source| Error::Read { path: args.cache.clone(), source })?;
    let fetcher = Fetcher::new(args.forge, args.cache);
    let server = tiny_http::Server::http(args.listen).map_err(Error::Listen)?;
    eprintln!("serving pipelines for {} repo(s) on {}", repos.len(), args.listen);

    for request in server.incoming_requests() {
        handle(&repos, &branches, &fetcher, request);
    }
    Ok(())
}

/// An error and its causes on one line.
fn chain(error: &dyn std::error::Error) -> String {
    let mut out = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        out.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    out
}

/// Empties (or creates) the cache directory, keeping the directory itself
/// (systemd owns it).
fn clear(dir: &PathBuf) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() && !path.is_symlink() {
            std::fs::remove_dir_all(&path)?;
        } else {
            std::fs::remove_file(&path)?;
        }
    }
    Ok(())
}

fn handle(
    repos: &BTreeSet<RepoName>,
    branches: &BTreeMap<RepoName, BranchName>,
    fetcher: &Fetcher,
    mut request: tiny_http::Request,
) {
    let reply = |request: tiny_http::Request, status: u16, body: Vec<u8>| {
        let header = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
            .expect("static header is valid");
        let response = tiny_http::Response::from_data(body)
            .with_status_code(status)
            .with_header(header);
        if let Err(error) = request.respond(response) {
            eprintln!("could not send response: {error}");
        }
    };

    if request.method() != &tiny_http::Method::Post {
        return reply(request, 405, Vec::new());
    }

    let mut body = Vec::new();
    let read = request.as_reader().take(MAX_BODY_BYTES + 1).read_to_end(&mut body);
    if read.is_err() || body.len() as u64 > MAX_BODY_BYTES {
        return reply(request, 413, Vec::new());
    }

    let Ok(ConfigRequest { repo }) = serde_json::from_slice(&body) else {
        eprintln!("bad request: not a Woodpecker config request");
        return reply(request, 400, Vec::new());
    };

    let (Some(name), Some(branch)) = (RepoName::parse(&repo.full_name), BranchName::parse(&repo.default_branch)) else {
        eprintln!("bad request: invalid repo {:?} or branch {:?}", repo.full_name, repo.default_branch);
        return reply(request, 400, Vec::new());
    };

    if !repos.contains(&name) {
        eprintln!("{name}: not a multimeter repo, no pipelines");
        let none = serde_json::to_vec(&ConfigResponse { configs: &[] }).expect("serialisable");
        return reply(request, 200, none);
    }

    let branch = branches.get(&name).cloned().unwrap_or(branch);
    match fetcher.files(&name, &branch) {
        Ok(configs) => {
            eprintln!("{name}: served {} pipeline(s) from {branch}", configs.len());
            let body = serde_json::to_vec(&ConfigResponse { configs: &configs }).expect("serialisable");
            reply(request, 200, body);
        }
        Err(error) => {
            // Fail closed: Woodpecker marks the pipeline as errored.
            eprintln!("{name}: refused: {}", chain(&error));
            reply(request, 500, Vec::new());
        }
    }
}

#[derive(Debug, Error)]
enum CheckError {
    #[error("could not read it: {0}")]
    Read(#[source] std::io::Error),

    #[error(transparent)]
    Policy(#[from] policy::PolicyError),
}

#[derive(Debug, Error)]
enum Error {
    #[error("usage: multimeter-config-extension --listen <loopback addr:port> --repos <repos.json> --cache <dir> [--forge https://github.com] [--pipeline-branches <branches.json>]")]
    Usage,

    #[error("refusing to listen on {0}: loopback addresses only")]
    NotLoopback(SocketAddr),

    #[error("could not read {path}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("invalid repos file")]
    Parse(#[from] serde_json::Error),

    #[error("invalid repo name in repos file: {0:?}")]
    BadRepo(String),

    #[error("invalid branch name in pipeline branches file: {0:?}")]
    BadBranch(String),

    #[error("could not listen: {0}")]
    Listen(Box<dyn std::error::Error + Send + Sync>),
}
