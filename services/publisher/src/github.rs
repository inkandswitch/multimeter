//! Posting as the GitHub App: one sticky comment and one check run per PR
//! and workflow.
//!
//! Each update opens a [`Session`]: a fresh installation token narrowed to
//! the one repository and to `pull_requests` and `checks` write, whatever
//! else the app may hold.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde::{Deserialize, Serialize};
use serde_json::json;
use thiserror::Error;

const API: &str = "https://api.github.com";
const PER_PAGE: usize = 100;
const MAX_PAGES: usize = 30;

pub struct App {
    http: ureq::Agent,
    id: u64,
    key: EncodingKey,
}

/// Authenticated for one repository.
pub struct Session<'a> {
    app: &'a App,
    owner: String,
    name: String,
    token: String,
    bot: String,
    app_id: u64,
}

/// A check run's state, as GitHub shows it: queued and in progress (with a
/// spinner) until completed with a conclusion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckState {
    Queued,
    InProgress,
    Completed(Conclusion),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conclusion {
    Cancelled,
    Failure,
    Skipped,
    Success,
}

pub struct Check<'a> {
    pub name: &'a str,
    pub head_sha: &'a str,
    pub state: CheckState,
    pub details_url: &'a str,
    pub title: &'a str,
    pub summary: &'a str,
}

impl App {
    /// `signing_key_pem`: the app's RS256 signing key (GitHub's "private key").
    pub fn new(id: u64, signing_key_pem: &[u8]) -> Result<Self, Error> {
        let http = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .into();
        Ok(Self { http, id, key: EncodingKey::from_rsa_pem(signing_key_pem)? })
    }

    pub fn session(&self, repo: &str) -> Result<Session<'_>, Error> {
        let (owner, name) = repo.split_once('/').ok_or_else(|| Error::Repo(repo.to_owned()))?;
        let jwt = self.jwt()?;
        let info: AppInfo = self.call("GET", &format!("{API}/app"), &jwt, &[], None)?;
        let installation: Installation =
            self.call("GET", &format!("{API}/repos/{owner}/{name}/installation"), &jwt, &[], None)?;
        let token: Token = self.call(
            "POST",
            &format!("{API}/app/installations/{}/access_tokens", installation.id),
            &jwt,
            &[],
            Some(json!({
                "repositories": [name],
                "permissions": { "checks": "write", "pull_requests": "write" },
            })),
        )?;
        Ok(Session {
            app: self,
            owner: owner.to_owned(),
            name: name.to_owned(),
            token: token.token,
            bot: format!("{}[bot]", info.slug),
            app_id: info.id,
        })
    }

    fn jwt(&self) -> Result<String, Error> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("after 1970").as_secs();
        // GitHub allows at most ten minutes; back-date for clock drift.
        let claims = Claims { iat: now - 60, exp: now + 9 * 60, iss: self.id.to_string() };
        Ok(jsonwebtoken::encode(&Header::new(Algorithm::RS256), &claims, &self.key)?)
    }

    fn call<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        url: &str,
        bearer: &str,
        query: &[(&str, &str)],
        body: Option<serde_json::Value>,
    ) -> Result<T, Error> {
        let auth = format!("Bearer {bearer}");
        let headers = [
            ("Accept", "application/vnd.github+json"),
            ("Authorization", auth.as_str()),
            ("User-Agent", "multimeter-publisher"),
            ("X-GitHub-Api-Version", "2022-11-28"),
        ];
        let path = url.strip_prefix(API).unwrap_or(url);
        let http_error = |e| Error::Http(format!("{method} {path}"), Box::new(e));
        let mut response = match (method, body) {
            ("GET", _) => {
                let request = headers.iter().fold(self.http.get(url), |r, (k, v)| r.header(*k, *v));
                query.iter().fold(request, |r, (k, v)| r.query(*k, *v)).call()
            }
            ("POST", Some(body)) => headers.iter().fold(self.http.post(url), |r, (k, v)| r.header(*k, *v)).send_json(body),
            ("PATCH", Some(body)) => headers.iter().fold(self.http.patch(url), |r, (k, v)| r.header(*k, *v)).send_json(body),
            _ => unreachable!("only the calls above are made"),
        }
        .map_err(http_error)?;
        response.body_mut().read_json().map_err(http_error)
    }
}

impl Session<'_> {
    /// Creates or updates the comment on `pr` that starts with `marker` and
    /// was written by this app.
    pub fn upsert_comment(&self, pr: u64, marker: &str, body: &str) -> Result<(), Error> {
        let mut existing = None;
        for page in 1..=MAX_PAGES {
            let comments: Vec<IssueComment> = self.get(
                &format!("issues/{pr}/comments"),
                &[("per_page", &PER_PAGE.to_string()), ("page", &page.to_string())],
            )?;
            let done = comments.len() < PER_PAGE;
            existing = comments
                .into_iter()
                .find(|c| c.user.login == self.bot && c.body.as_deref().is_some_and(|b| b.starts_with(marker)))
                .map(|c| c.id);
            if existing.is_some() || done {
                break;
            }
        }

        let payload = json!({ "body": body });
        match existing {
            Some(id) => self.send("PATCH", &format!("issues/comments/{id}"), payload),
            None => self.send("POST", &format!("issues/{pr}/comments"), payload),
        }
    }

    /// Creates or updates this app's check run `check.name` on the commit.
    pub fn upsert_check(&self, check: &Check<'_>) -> Result<(), Error> {
        let runs: CheckRuns = self.get(
            &format!("commits/{}/check-runs", check.head_sha),
            &[("check_name", check.name), ("filter", "latest")],
        )?;
        let existing = runs.check_runs.into_iter().find(|r| r.app.as_ref().is_some_and(|a| a.id == self.app_id));

        let (status, conclusion) = match check.state {
            CheckState::Queued => ("queued", None),
            CheckState::InProgress => ("in_progress", None),
            CheckState::Completed(c) => ("completed", Some(c.as_str())),
        };
        let mut payload = json!({
            "name": check.name,
            "status": status,
            "details_url": check.details_url,
            "output": { "title": check.title, "summary": check.summary },
        });
        if let Some(conclusion) = conclusion {
            payload["conclusion"] = json!(conclusion);
        }
        match existing {
            Some(run) => self.send("PATCH", &format!("check-runs/{}", run.id), payload),
            None => {
                payload["head_sha"] = json!(check.head_sha);
                self.send("POST", "check-runs", payload)
            }
        }
    }

    fn get<T: for<'de> Deserialize<'de>>(&self, path: &str, query: &[(&str, &str)]) -> Result<T, Error> {
        self.app.call("GET", &self.url(path), &self.token, query, None)
    }

    fn send(&self, method: &str, path: &str, body: serde_json::Value) -> Result<(), Error> {
        self.app.call::<serde_json::Value>(method, &self.url(path), &self.token, &[], Some(body)).map(drop)
    }

    fn url(&self, path: &str) -> String {
        format!("{API}/repos/{}/{}/{path}", self.owner, self.name)
    }
}

impl Conclusion {
    fn as_str(self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Failure => "failure",
            Self::Skipped => "skipped",
            Self::Success => "success",
        }
    }
}

#[derive(Serialize)]
struct Claims {
    iat: u64,
    exp: u64,
    iss: String,
}

#[derive(Deserialize)]
struct AppInfo {
    id: u64,
    slug: String,
}

#[derive(Deserialize)]
struct Installation {
    id: u64,
}

#[derive(Deserialize)]
struct Token {
    token: String,
}

#[derive(Deserialize)]
struct IssueComment {
    id: u64,
    body: Option<String>,
    user: User,
}

#[derive(Deserialize)]
struct User {
    login: String,
}

#[derive(Deserialize)]
struct CheckRuns {
    check_runs: Vec<CheckRun>,
}

#[derive(Deserialize)]
struct CheckRun {
    id: u64,
    app: Option<AppRef>,
}

#[derive(Deserialize)]
struct AppRef {
    id: u64,
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("invalid GitHub App signing key")]
    Key(#[from] jsonwebtoken::errors::Error),

    #[error("not an owner/name repository: {0}")]
    Repo(String),

    #[error("GitHub request {0} failed")]
    Http(String, #[source] Box<ureq::Error>),
}
