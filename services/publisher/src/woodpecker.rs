//! Which job produced a spool entry, from Woodpecker's own records.
//!
//! The bench VM runs one workflow per boot. The host noted when the VM booted
//! and powered off; Woodpecker records which agent ran each workflow and when.
//! The workflow our agent ran inside that window is the job, so a job cannot
//! claim to be another repo's, pipeline's or PR's.

use std::time::Duration;

use serde::Deserialize;
use thiserror::Error;

/// Allowance for clock reads on either side of the boot/power-off window.
const SLACK_SECS: i64 = 5;

/// Pipelines per page, and how many pages back a search may go.
const PAGE: usize = 50;
const MAX_PAGES: usize = 10;

pub struct Client {
    http: ureq::Agent,
    base: String,
    token: String,
}

/// The job behind a spool entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// `owner/name` as the forge spells it.
    pub repo: String,
    pub repo_id: i64,
    pub pipeline: i64,
    pub workflow: String,
    pub event: String,
    pub commit: String,
    pub pull_request: Option<u64>,
    /// Stopped before it finished (a newer push, a user, a server restart):
    /// its results are partial.
    pub cancelled: bool,
}

/// Where a PR's workflow stands, for the comment while it has no results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub repo: String,
    pub repo_id: i64,
    pub pipeline: i64,
    pub pull_request: u64,
    pub commit: String,
    pub workflow: String,
    pub stage: Stage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Needs approval from someone with write access.
    Waiting,
    Queued,
    Running,
    /// Killed or cancelled, e.g. superseded by a newer push.
    Cancelled,
    Declined,
    /// Done; the results (if any) arrive through the spool.
    Finished,
}

impl Progress {
    pub fn url(&self, public: &str) -> String {
        format!("{public}/repos/{}/pipeline/{}", self.repo_id, self.pipeline)
    }
}

impl Job {
    pub fn url(&self, public: &str) -> String {
        format!("{public}/repos/{}/pipeline/{}", self.repo_id, self.pipeline)
    }
}

impl Client {
    pub fn new(base: String, token: String) -> Self {
        let http = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .into();
        Self { http, base, token }
    }

    /// The workflow the bench VM's agent ran between `booted` and `stopped`
    /// (unix seconds), among `repos`. `None` if Woodpecker has none (yet);
    /// with `explain`, logs what it compared.
    ///
    /// The agent is the one holding `agent_token` (the VM's token, from
    /// sops), not one found by name: names are labels, and agents left over
    /// from earlier registrations may share them.
    pub fn identify(
        &self,
        repos: &[String],
        agent_token: &str,
        booted: Option<i64>,
        stopped: i64,
        explain: bool,
    ) -> Result<Option<Job>, Error> {
        let agents: Vec<i64> = self
            .get::<Vec<Agent>>("/api/agents", &[])?
            .into_iter()
            .filter(|a| !a.token.is_empty() && a.token == agent_token)
            .map(|a| a.id)
            .collect();
        if agents.is_empty() {
            return Err(Error::NoAgent);
        }

        let from = booted.unwrap_or(stopped - 24 * 3600) - SLACK_SECS;
        let to = stopped + SLACK_SECS;
        let within = |started: i64, finished: i64| started >= from && finished > 0 && finished <= to;

        let mut found = Vec::new();
        let mut seen = Vec::new();
        for full_name in repos {
            // Listed in multimeter but not (yet) activated in Woodpecker.
            let repo: Repo = match self.get(&format!("/api/repos/lookup/{full_name}"), &[]) {
                Err(Error::Http(_, e)) if matches!(*e, ureq::Error::StatusCode(404)) => continue,
                other => other?,
            };
            // Newest first. Page back until a whole page was created a day
            // before the window: a long job (nightly) can have many newer
            // pipelines queued behind it.
            let mut candidates = Vec::new();
            for page in 1..=MAX_PAGES {
                let pipelines: Vec<Pipeline> = self.get(
                    &format!("/api/repos/{}/pipelines", repo.id),
                    &[("perPage", &PAGE.to_string()), ("page", &page.to_string())],
                )?;
                let last = pipelines.len() < PAGE || pipelines.iter().all(|p| p.created > 0 && p.created < from - 24 * 3600);
                candidates.extend(pipelines);
                if last {
                    break;
                }
            }
            for summary in candidates {
                // Can't contain the window's workflow.
                if summary.started == 0 || summary.started > to || (summary.finished > 0 && summary.finished < from) {
                    continue;
                }
                let pipeline: Pipeline =
                    self.get(&format!("/api/repos/{}/pipelines/{}", repo.id, summary.number), &[])?;
                for workflow in &pipeline.workflows {
                    seen.push(format!(
                        "{full_name}#{} {} agent {} {}..{}",
                        pipeline.number, workflow.name, workflow.agent_id, workflow.started, workflow.finished
                    ));
                    if agents.contains(&workflow.agent_id) && within(workflow.started, workflow.finished) {
                        found.push(Job {
                            repo: repo.full_name.clone(),
                            repo_id: repo.id,
                            pipeline: pipeline.number,
                            workflow: workflow.name.clone(),
                            event: pipeline.event.clone(),
                            commit: pipeline.commit.clone(),
                            pull_request: pull_request(&pipeline.event, &pipeline.r#ref),
                            cancelled: matches!(workflow.state, Status::Killed | Status::Canceled),
                        });
                    }
                }
            }
        }

        match found.len() {
            0 => {
                if explain {
                    tracing::info!(
                        "no workflow on agent(s) {agents:?} within {from}..{to}; candidates: {}",
                        if seen.is_empty() { "none".into() } else { seen.join("; ") }
                    );
                }
                Ok(None)
            }
            1 => Ok(found.pop()),
            n => Err(Error::Ambiguous(n)),
        }
    }

    /// Pull request pipelines' `workflows` (by name) that are unfinished or
    /// finished after `since` (unix seconds), and where they stand. Repos
    /// Woodpecker doesn't know are skipped.
    pub fn progress(&self, repos: &[String], workflows: &[String], since: i64) -> Result<Vec<Progress>, Error> {
        let mut out = Vec::new();
        for full_name in repos {
            let repo: Repo = match self.get(&format!("/api/repos/lookup/{full_name}"), &[]) {
                Err(Error::Http(_, e)) if matches!(*e, ureq::Error::StatusCode(404)) => continue,
                other => other?,
            };
            let recent: Vec<Pipeline> = self.get(
                &format!("/api/repos/{}/pipelines", repo.id),
                &[("perPage", "10"), ("event", "pull_request")],
            )?;
            for summary in recent {
                let Some(pull_request) = pull_request(&summary.event, &summary.r#ref) else { continue };
                if summary.finished > 0 && summary.finished < since {
                    continue;
                }
                let pipeline: Pipeline =
                    self.get(&format!("/api/repos/{}/pipelines/{}", repo.id, summary.number), &[])?;
                for workflow in pipeline.workflows.iter().filter(|w| workflows.contains(&w.name)) {
                    out.push(Progress {
                        repo: repo.full_name.clone(),
                        repo_id: repo.id,
                        pipeline: pipeline.number,
                        pull_request,
                        commit: pipeline.commit.clone(),
                        workflow: workflow.name.clone(),
                        stage: stage(pipeline.status, workflow.state),
                    });
                }
            }
        }
        Ok(out)
    }

    /// Whether pull request `pr` has a pipeline newer than `pipeline`, so
    /// results of `pipeline` would describe an outdated commit.
    pub fn superseded(&self, full_name: &str, pr: u64, pipeline: i64) -> Result<bool, Error> {
        let repo: Repo = self.get(&format!("/api/repos/lookup/{}", full_name.to_ascii_lowercase()), &[])?;
        let recent: Vec<Pipeline> = self.get(
            &format!("/api/repos/{}/pipelines", repo.id),
            &[("perPage", &PAGE.to_string()), ("event", "pull_request")],
        )?;
        Ok(recent.iter().any(|p| p.number > pipeline && pull_request(&p.event, &p.r#ref) == Some(pr)))
    }

    fn get<T: for<'de> Deserialize<'de>>(&self, path: &str, query: &[(&str, &str)]) -> Result<T, Error> {
        let mut request = self
            .http
            .get(format!("{}{path}", self.base))
            .header("Authorization", format!("Bearer {}", self.token));
        for (k, v) in query {
            request = request.query(*k, *v);
        }
        let mut response = request.call().map_err(|e| Error::Http(path.to_owned(), Box::new(e)))?;
        response
            .body_mut()
            .read_json()
            .map_err(|e| Error::Http(path.to_owned(), Box::new(e)))
    }
}

/// Approval is decided per pipeline; everything else per workflow.
fn stage(pipeline: Status, workflow: Status) -> Stage {
    match (pipeline, workflow) {
        (Status::Blocked, _) => Stage::Waiting,
        (Status::Declined, _) => Stage::Declined,
        (_, Status::Running) => Stage::Running,
        (_, Status::Killed | Status::Canceled | Status::Skipped) => Stage::Cancelled,
        (_, Status::Success | Status::Failure | Status::Error) => Stage::Finished,
        _ => Stage::Queued,
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Status {
    Blocked,
    Canceled,
    Declined,
    Error,
    Failure,
    Killed,
    Running,
    Skipped,
    Success,
    #[default]
    #[serde(other)]
    Pending, // also "created" and anything new
}

/// `refs/pull/<n>/head` (GitHub) or `/merge`.
fn pull_request(event: &str, r#ref: &str) -> Option<u64> {
    if event != "pull_request" {
        return None;
    }
    r#ref.strip_prefix("refs/pull/")?.split('/').next()?.parse().ok()
}

#[derive(Deserialize)]
struct Agent {
    id: i64,
    #[serde(default)]
    token: String,
}

#[derive(Deserialize)]
struct Repo {
    id: i64,
    full_name: String,
}

#[derive(Deserialize)]
struct Pipeline {
    number: i64,
    #[serde(default)]
    event: String,
    #[serde(default)]
    commit: String,
    #[serde(default)]
    r#ref: String,
    #[serde(default)]
    status: Status,
    #[serde(default)]
    created: i64,
    #[serde(default)]
    started: i64,
    #[serde(default)]
    finished: i64,
    #[serde(default)]
    workflows: Vec<Workflow>,
}

#[derive(Deserialize)]
struct Workflow {
    name: String,
    #[serde(default)]
    state: Status,
    #[serde(default)]
    started: i64,
    #[serde(default)]
    finished: i64,
    #[serde(default)]
    agent_id: i64,
}

/// Worth retrying: transport errors, timeouts, rate limits, server errors.
/// Other 4xx answers won't change by asking again.
pub fn transient(error: &ureq::Error) -> bool {
    match error {
        ureq::Error::StatusCode(code) => *code == 408 || *code == 429 || *code >= 500,
        _ => true,
    }
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("Woodpecker request {0} failed")]
    Http(String, #[source] Box<ureq::Error>),

    #[error("no Woodpecker agent has the bench VM's token")]
    NoAgent,

    #[error("{0} workflows ran on our agent in one VM boot; refusing to guess")]
    Ambiguous(usize),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_is_per_pipeline_and_the_rest_per_workflow() {
        assert_eq!(stage(Status::Blocked, Status::Pending), Stage::Waiting);
        assert_eq!(stage(Status::Declined, Status::Pending), Stage::Declined);
        assert_eq!(stage(Status::Running, Status::Pending), Stage::Queued);
        assert_eq!(stage(Status::Running, Status::Running), Stage::Running);
        assert_eq!(stage(Status::Killed, Status::Killed), Stage::Cancelled);
        assert_eq!(stage(Status::Running, Status::Success), Stage::Finished);
    }

    #[test]
    fn unknown_states_read_as_pending() {
        let w: Workflow = serde_json::from_str(r#"{"name":"bench","state":"created"}"#).unwrap();
        assert_eq!(w.state, Status::Pending);
    }

    #[test]
    fn pull_request_number_only_for_pull_request_events() {
        assert_eq!(pull_request("pull_request", "refs/pull/12/head"), Some(12));
        assert_eq!(pull_request("pull_request", "refs/pull/12/merge"), Some(12));
        assert_eq!(pull_request("manual", "refs/pull/12/head"), None);
        assert_eq!(pull_request("pull_request", "refs/heads/main"), None);
    }
}
