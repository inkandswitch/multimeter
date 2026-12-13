//! multimeter-publisher: posts benchmark results from the bench VM.
//!
//! The VM never holds a secret, so it cannot post anything itself. Each job
//! writes its results to a share; when the VM powers off, the host moves them
//! into the spool (modules/vm.nix). For every spool entry this service:
//!
//! 1. asks Woodpecker which workflow our agent ran during that VM boot: the
//!    repo, pipeline and PR come from there, never from the job's files
//!    ([`woodpecker`]);
//! 2. validates the files, all written by job code ([`validate`]);
//! 3. uploads what may be published, plus a sanitised HTML report, to Spaces
//!    ([`page`], [`spaces`]);
//! 4. creates or updates its comment and `multimeter / <workflow>` check on
//!    the PR as the GitHub App ([`comment`], [`github`]).
//!
//! Until then it keeps both showing where the run stands: waiting for
//! approval, queued, running, cancelled ([`progress`]).
//!
//! Runs that are not pull requests (manual, push) are uploaded and logged.

#![forbid(unsafe_code)]

mod comment;
mod discord;
mod github;
mod graph;
mod history;
mod page;
mod progress;
mod spaces;
mod spool;
mod validate;
mod woodpecker;

use std::{
    cell::RefCell,
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
    time::Duration,
};

use thiserror::Error;
use tracing::{error, info, warn};

use crate::{
    comment::{Comment, Status},
    discord::{Discord, Kind, Message},
    github::{Check, CheckState, Conclusion},
    progress::{Tracker, Update},
    spaces::Spaces,
    spool::Entry,
    validate::Outcome,
    woodpecker::{Job, Progress, Stage},
};

const TITLE: &str = "Automerge benchmark battery";

/// Finished pipelines older than this are no longer followed.
const FOLLOW_SECS: i64 = 15 * 60;

/// How long to keep retrying an entry: Woodpecker or GitHub may be down, or
/// the results may not match a job because of a publisher bug. Long enough
/// to deploy a fix without losing results; the spool itself is bounded
/// (`multimeter.vm.spoolEntries`).
const RETRY_FOR_SECS: i64 = 6 * 3600;

struct Publisher {
    spool: PathBuf,
    work: PathBuf,
    public_url: String,
    agent_token: String,
    repos: Vec<String>,
    woodpecker: woodpecker::Client,
    github: github::App,
    spaces: Spaces,
    /// Entries already explained as waiting (logged once each).
    waiting: RefCell<BTreeSet<String>>,
    /// Workflows that get a comment and a check while they run.
    comment_workflows: Vec<String>,
    /// Scheduled workflows whose runs build a history (trend page).
    history_workflows: Vec<String>,
    history: PathBuf,
    tracker: RefCell<Tracker>,
    discord: Option<Discord>,
}

fn main() -> ExitCode {
    tracing_subscriber::fmt().without_time().with_target(false).init();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!("{}", chain(&e));
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Error> {
    let args = Args::parse()?;
    let publisher = Publisher {
        repos: serde_json::from_slice(&read(&args.repos)?).map_err(Error::Repos)?,
        woodpecker: woodpecker::Client::new(args.woodpecker, secret(&args.woodpecker_token)?),
        github: github::App::new(args.github_app_id, &read(&args.github_key)?)?,
        spaces: Spaces {
            aws: args.aws,
            bucket: args.spaces_bucket,
            region: args.spaces_region,
            access_key: secret(&args.spaces_access_key)?,
            secret_key: secret(&args.spaces_secret_key)?,
        },
        waiting: RefCell::default(),
        comment_workflows: args.comment_workflows.split(',').map(str::to_owned).filter(|w| !w.is_empty()).collect(),
        history_workflows: args.history_workflows.split(',').map(str::to_owned).filter(|w| !w.is_empty()).collect(),
        history: args.history,
        tracker: RefCell::default(),
        discord: args.discord_webhook.as_deref().map(secret).transpose()?.map(Discord::new).transpose()?,
        spool: args.spool,
        work: args.work,
        public_url: args.public_url,
        agent_token: secret(&args.agent_token)?,
    };
    info!("watching {} for {} repo(s)", publisher.spool.display(), publisher.repos.len());

    loop {
        publisher.follow();
        for entry in spool::entries(&publisher.spool).map_err(Error::Spool)? {
            publisher.handle(entry);
        }
        if args.once {
            return Ok(());
        }
        thread::sleep(Duration::from_secs(15));
    }
}

impl Publisher {
    /// Brings PR comments and checks up to date with runs in progress.
    fn follow(&self) {
        let now = spool::now();
        let mut runs = match self.woodpecker.progress(&self.repos, &self.comment_workflows, now - FOLLOW_SECS) {
            Ok(runs) => runs,
            Err(e) => return warn!("following pull requests: {}", chain(&e)),
        };
        runs.sort_by_key(|run| run.pipeline);
        for run in runs {
            let Some(update) = self.tracker.borrow_mut().observe(&run, now) else { continue };
            match self.post_progress(&run, update) {
                Ok(()) => {
                    info!("{}#{} {}: {}", run.repo, run.pull_request, run.workflow, update.text().0);
                    self.tracker.borrow_mut().posted(&run, update);
                    self.notify_progress(&run, update);
                }
                Err(e) => warn!("{}#{}: {} (will retry)", run.repo, run.pull_request, chain(&e)),
            }
        }
    }

    fn notify_progress(&self, run: &Progress, update: Update) {
        let pipeline = run.url(&self.public_url);
        let (kind, what) = match update {
            Update::Show(Stage::Waiting) => (Kind::Attention, "is waiting for approval"),
            Update::NoResults => (Kind::Failure, "finished without results"),
            _ => return,
        };
        self.notify(&Message {
            kind,
            title: &format!("{}#{}: `{}` {what}", run.repo, run.pull_request, run.workflow),
            url: &pipeline,
            description: &format!("Commit `{}`. Open the pipeline in multimeter.", short(&run.commit)),
        });
    }

    fn notify(&self, message: &Message<'_>) {
        if let Some(discord) = &self.discord {
            if let Err(e) = discord.send(message) {
                warn!("Discord: {}", chain(&e));
            }
        }
    }

    fn post_progress(&self, run: &Progress, update: Update) -> Result<(), Error> {
        let (label, note) = update.text();
        let pipeline = run.url(&self.public_url);
        let marker = comment::marker(&run.workflow);
        let (status, state) = match update {
            Update::Show(Stage::Waiting | Stage::Queued) => (Status::Progress { label, note }, CheckState::Queued),
            Update::Show(Stage::Running) => (Status::Progress { label, note }, CheckState::InProgress),
            Update::Show(Stage::Cancelled) => (Status::Progress { label, note }, CheckState::Completed(Conclusion::Cancelled)),
            Update::Show(Stage::Declined) => (Status::Progress { label, note }, CheckState::Completed(Conclusion::Skipped)),
            Update::Show(Stage::Finished) | Update::NoResults => {
                (Status::Failed { reason: note }, CheckState::Completed(Conclusion::Failure))
            }
        };
        let body = Comment { marker: &marker, title: TITLE, base: None, head: short(&run.commit), status, assets: None, pipeline: &pipeline }
            .render();
        let session = self.github.session(&run.repo)?;
        session.upsert_comment(run.pull_request, &marker, &body)?;
        session.upsert_check(&Check {
            name: &check_name(&run.workflow),
            head_sha: &run.commit,
            state,
            details_url: &pipeline,
            title: &sentence(label),
            summary: note,
        })?;
        Ok(())
    }

    fn handle(&self, entry: Entry) {
        let name = entry.name().to_owned();
        let vm = match entry.vm() {
            Ok(vm) => vm,
            Err(e) => {
                warn!("{name}: no usable vm.json ({e}); dropping");
                return drop_entry(entry);
            }
        };
        let age = entry.age(&vm);

        match self.publish(&entry, vm.booted, vm.stopped) {
            Ok(url) => {
                info!("{name}: published {url}");
                drop_entry(entry);
            }
            Err(Error::NotYet) if age < RETRY_FOR_SECS => {}
            Err(Error::NotYet) => {
                warn!("{name}: no Woodpecker workflow matches this VM boot; dropping");
                drop_entry(entry);
            }
            Err(e) if e.retry() && age < RETRY_FOR_SECS => warn!("{name}: {} (will retry)", chain(&e)),
            Err(e) => {
                error!("{name}: {}; dropping", chain(&e));
                drop_entry(entry);
            }
        }
    }

    /// Returns where the run can be seen.
    fn publish(&self, entry: &Entry, booted: Option<i64>, stopped: i64) -> Result<String, Error> {
        let explain = self.waiting.borrow_mut().insert(entry.name().to_owned());
        if explain {
            info!("{}: new results (VM booted {booted:?}, stopped {stopped})", entry.name());
        }
        let job = self
            .woodpecker
            .identify(&self.repos, &self.agent_token, booted, stopped, explain)?
            .ok_or(Error::NotYet)?;
        if job.cancelled {
            // The comment and check say "cancelled" (see `follow`).
            return Ok(format!("nothing: {}#{} was cancelled, its partial results discarded", job.repo, job.pipeline));
        }
        let files = entry.files();
        let outcome = validate::results(&files);

        let uploaded = match entry.uploaded() {
            Some(url) => Some(url),
            None => self.upload(entry, &job, &files, &outcome)?,
        };

        let seen = match job.pull_request {
            Some(pr) => {
                self.comment(&job, pr, &files, &outcome, uploaded.as_deref())?;
                format!("{}#{pr}", job.repo)
            }
            None => {
                // Scheduled runs only: a manual run may have been pointed at
                // any commit (BENCH_HEAD), and would distort the trend.
                if job.event == "cron" && self.history_workflows.contains(&job.workflow) {
                    self.record_history(&job, &outcome, &files, uploaded.as_deref(), entry.name())?;
                }
                if job.event == "cron" {
                    self.notify_scheduled(&job, &outcome, uploaded.as_deref());
                }
                uploaded.clone().unwrap_or_else(|| job.url(&self.public_url))
            }
        };
        if let Err(rejected) = &outcome {
            warn!("{}: results rejected: {rejected}", entry.name());
        }
        Ok(seen)
    }

    /// Adds a successful run to its workflow's history and republishes the
    /// trend page at `history/<repo>/<workflow>/`.
    fn record_history(
        &self,
        job: &Job,
        outcome: &Result<Outcome, validate::Rejected>,
        files: &Path,
        report: Option<&str>,
        entry: &str,
    ) -> Result<(), Error> {
        let Ok(Outcome::Succeeded { .. }) = outcome else { return Ok(()) };
        let repo = job.repo.to_ascii_lowercase();
        let mut history = history::History::open(&self.history, &repo, &job.workflow).map_err(Error::Stage)?;
        history
            .add(history::Night {
                commit: job.commit.clone(),
                time: spool::now(),
                pipeline: job.pipeline,
                report: report.map(|r| format!("{r}/index.html")),
                values: history::values(&files.join("after.json")).map_err(Error::Stage)?,
            })
            .map_err(Error::Stage)?;

        let page = self.work.join(format!("history-{entry}"));
        let _ = fs::remove_dir_all(&page);
        history
            .write_page(&page, &format!("{} {} history", job.repo, job.workflow))
            .map_err(Error::Stage)?;
        let prefix = format!("history/{repo}/{}", job.workflow);
        self.spaces.upload(&page, &prefix)?;
        let _ = fs::remove_dir_all(&page);
        info!("{}: history updated: {}/index.html", job.repo, self.spaces.url(&prefix));
        Ok(())
    }

    /// Scheduled runs (nightly) have no PR to comment on: Discord hears
    /// about them only if something got slower or the run failed.
    fn notify_scheduled(&self, job: &Job, outcome: &Result<Outcome, validate::Rejected>, assets: Option<&str>) {
        let report = assets.map(|a| format!("{a}/index.html")).unwrap_or_else(|| job.url(&self.public_url));
        match outcome {
            Ok(Outcome::Succeeded { base, head, slower }) if *slower > 0 => self.notify(&Message {
                kind: Kind::Regression,
                title: &format!("{} {}: {slower} benchmark(s) slower", job.repo, job.workflow),
                url: &report,
                description: &format!("`{}` compared with `{}`.", head.short(), base.short()),
            }),
            Ok(Outcome::Succeeded { .. }) => {}
            Ok(Outcome::Failed { .. }) | Err(_) => self.notify(&Message {
                kind: Kind::Failure,
                title: &format!("{} {}: run failed", job.repo, job.workflow),
                url: &job.url(&self.public_url),
                description: &format!("Commit `{}`. See the pipeline.", short(&job.commit)),
            }),
        }
    }

    /// Stages and uploads what may be published; remembers it in the entry.
    fn upload(
        &self,
        entry: &Entry,
        job: &Job,
        files: &Path,
        outcome: &Result<Outcome, validate::Rejected>,
    ) -> Result<Option<String>, Error> {
        let work = self.work.join(entry.name());
        let _ = fs::remove_dir_all(&work);
        let assets = work.join("assets");
        match outcome {
            Ok(Outcome::Succeeded { base, head, .. }) => {
                page::stage(files, &assets, Some(&page::Header { title: TITLE, base, head }))
            }
            Ok(Outcome::Failed { .. }) => page::stage(files, &assets, None),
            Err(_) => Ok(()),
        }
        .map_err(Error::Stage)?;
        if !assets.is_dir() {
            return Ok(None);
        }

        let prefix = format!("runs/{}/{}/{}", job.repo.to_ascii_lowercase(), job.pipeline, entry.name());
        self.spaces.upload(&assets, &prefix)?;
        let _ = fs::remove_dir_all(&work);
        let url = self.spaces.url(&prefix);
        entry.mark_uploaded(&url).map_err(Error::Stage)?;
        Ok(Some(url))
    }

    fn comment(
        &self,
        job: &Job,
        pr: u64,
        files: &Path,
        outcome: &Result<Outcome, validate::Rejected>,
        assets: Option<&str>,
    ) -> Result<(), Error> {
        let comparison;
        let rejected;
        let (base, head, status) = match outcome {
            Ok(Outcome::Succeeded { base, .. }) => {
                comparison = fs::read_to_string(files.join("comparison.md")).map_err(Error::Stage)?;
                // Head as Woodpecker knows it; base is the job's (a label).
                (Some(base.short()), short(&job.commit), Status::Succeeded { comparison: &comparison })
            }
            Ok(Outcome::Failed { summary }) => (None, short(&job.commit), Status::Failed { reason: summary }),
            Err(e) => {
                rejected = format!("the run's results were rejected: {e}");
                (None, short(&job.commit), Status::Failed { reason: &rejected })
            }
        };
        let key = progress::Key { repo: job.repo.clone(), pull_request: pr, workflow: job.workflow.clone() };
        // Ask Woodpecker too: the tracker forgets on restart.
        if self.tracker.borrow().superseded(&key, job.pipeline) || self.woodpecker.superseded(&job.repo, pr, job.pipeline)? {
            info!("{}#{pr}: results of pipeline {} superseded by a newer run; not posted", job.repo, job.pipeline);
            return Ok(());
        }

        let (state, title, summary) = match &status {
            Status::Succeeded { .. } => (
                CheckState::Completed(Conclusion::Success),
                "Results posted".to_owned(),
                format!("The comparison is in this pull request's comments; full report: {}/index.html", assets.unwrap_or("")),
            ),
            Status::Failed { reason } | Status::Progress { note: reason, .. } => {
                (CheckState::Completed(Conclusion::Failure), "Failed".to_owned(), (*reason).to_owned())
            }
        };
        let pipeline = job.url(&self.public_url);
        let marker = comment::marker(&job.workflow);
        let body = Comment { marker: &marker, title: TITLE, base, head, status, assets, pipeline: &pipeline }.render();
        let session = self.github.session(&job.repo)?;
        session.upsert_comment(pr, &marker, &body)?;
        session.upsert_check(&Check {
            name: &check_name(&job.workflow),
            head_sha: &job.commit,
            state,
            details_url: &pipeline,
            title: &title,
            summary: &summary,
        })?;
        self.tracker.borrow_mut().done(key, job.pipeline);

        // Job-supplied text stays out of Discord: counts and links only.
        let pr_url = format!("https://github.com/{}/pull/{pr}", job.repo);
        match outcome {
            Ok(Outcome::Succeeded { slower, .. }) if *slower > 0 => self.notify(&Message {
                kind: Kind::Regression,
                title: &format!("{}#{pr}: {slower} benchmark(s) slower", job.repo),
                url: &pr_url,
                description: &format!("Full report: {}/index.html", assets.unwrap_or("")),
            }),
            Ok(Outcome::Succeeded { .. }) => {}
            Ok(Outcome::Failed { .. }) | Err(_) => self.notify(&Message {
                kind: Kind::Failure,
                title: &format!("{}#{pr}: `{}` run failed", job.repo, job.workflow),
                url: &pr_url,
                description: &format!("See the pull request's comment and the pipeline: {pipeline}"),
            }),
        }
        Ok(())
    }
}

fn drop_entry(entry: Entry) {
    let name = entry.name().to_owned();
    if let Err(e) = entry.remove() {
        error!("{name}: could not remove from the spool: {e}");
    }
}

fn check_name(workflow: &str) -> String {
    format!("multimeter / {workflow}")
}

/// "waiting for approval" → "Waiting for approval".
fn sentence(label: &str) -> String {
    let mut chars = label.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

fn read(path: &Path) -> Result<Vec<u8>, Error> {
    fs::read(path).map_err(|e| Error::Read(path.to_owned(), e))
}

fn secret(path: &Path) -> Result<String, Error> {
    Ok(String::from_utf8_lossy(&read(path)?).trim().to_owned())
}

fn chain(error: &dyn std::error::Error) -> String {
    let mut out = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        out.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    out
}

struct Args {
    spool: PathBuf,
    work: PathBuf,
    woodpecker: String,
    woodpecker_token: PathBuf,
    public_url: String,
    agent_token: PathBuf,
    repos: PathBuf,
    github_app_id: u64,
    github_key: PathBuf,
    aws: PathBuf,
    spaces_bucket: String,
    spaces_region: String,
    spaces_access_key: PathBuf,
    spaces_secret_key: PathBuf,
    comment_workflows: String,
    history_workflows: String,
    history: PathBuf,
    discord_webhook: Option<PathBuf>,
    once: bool,
}

impl Args {
    fn parse() -> Result<Self, Error> {
        let mut values = std::collections::BTreeMap::new();
        let mut once = false;
        let mut args = std::env::args().skip(1);
        while let Some(flag) = args.next() {
            if flag == "--once" {
                once = true;
                continue;
            }
            let name = flag.strip_prefix("--").ok_or(Error::Usage)?.to_owned();
            values.insert(name, args.next().ok_or(Error::Usage)?);
        }
        let mut take = |name: &str| values.remove(name).ok_or(Error::Usage);
        let parsed = Self {
            spool: take("spool")?.into(),
            work: take("work")?.into(),
            woodpecker: take("woodpecker")?,
            woodpecker_token: take("woodpecker-token")?.into(),
            public_url: take("public-url")?.trim_end_matches('/').to_owned(),
            agent_token: take("agent-token")?.into(),
            repos: take("repos")?.into(),
            github_app_id: take("github-app-id")?.parse().map_err(|_| Error::Usage)?,
            github_key: take("github-key")?.into(),
            aws: take("aws")?.into(),
            spaces_bucket: take("spaces-bucket")?,
            spaces_region: take("spaces-region")?,
            spaces_access_key: take("spaces-access-key")?.into(),
            spaces_secret_key: take("spaces-secret-key")?.into(),
            comment_workflows: take("comment-workflows")?,
            history_workflows: take("history-workflows")?,
            history: take("history")?.into(),
            discord_webhook: values.remove("discord-webhook").map(PathBuf::from),
            once,
        };
        if !values.is_empty() {
            return Err(Error::Usage);
        }
        Ok(parsed)
    }
}

#[derive(Debug, Error)]
enum Error {
    #[error(
        "usage: multimeter-publisher --spool DIR --work DIR --woodpecker URL --woodpecker-token FILE \
         --public-url URL --agent-token FILE --repos FILE --github-app-id ID --github-key FILE --aws PATH \
         --spaces-bucket NAME --spaces-region REGION --spaces-access-key FILE --spaces-secret-key FILE --comment-workflows NAME[,NAME…] --history-workflows NAME[,NAME…] --history DIR [--discord-webhook FILE] [--once]"
    )]
    Usage,

    #[error("could not read {0}")]
    Read(PathBuf, #[source] std::io::Error),

    #[error("invalid repos file")]
    Repos(#[source] serde_json::Error),

    #[error("could not read the spool")]
    Spool(#[source] std::io::Error),

    #[error("no Woodpecker workflow matches this VM boot yet")]
    NotYet,

    #[error("could not stage the files to upload")]
    Stage(#[source] std::io::Error),

    #[error(transparent)]
    Woodpecker(#[from] woodpecker::Error),

    #[error(transparent)]
    Spaces(#[from] spaces::Error),

    #[error(transparent)]
    Github(#[from] github::Error),

    #[error(transparent)]
    Discord(#[from] discord::Error),
}

impl Error {
    /// Worth trying again later (network, services), as opposed to a
    /// problem with the entry itself.
    fn retry(&self) -> bool {
        match self {
            Self::Woodpecker(woodpecker::Error::Http(_, e)) | Self::Github(github::Error::Http(_, e)) => {
                woodpecker::transient(e)
            }
            Self::Woodpecker(woodpecker::Error::NoAgent) | Self::Spaces(_) => true,
            _ => false,
        }
    }
}
