//! Keeps a PR's comment showing where its run stands until the results
//! arrive: waiting for approval, queued, running, cancelled, declined.
//!
//! Posts only when something changes. Results come through the spool
//! (`main.rs`), which marks the run as done here; a run that finishes
//! without results is reported as such after a grace period.

use std::collections::BTreeMap;

use crate::woodpecker::{Progress, Stage};

/// How long after a workflow finishes its results may take to arrive
/// (VM power-off, spool, upload) before the comment says there are none.
const RESULTS_GRACE_SECS: i64 = 180;

/// One comment: a workflow's on one PR.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub repo: String,
    pub pull_request: u64,
    pub workflow: String,
}

impl Key {
    pub fn of(progress: &Progress) -> Self {
        Self {
            repo: progress.repo.clone(),
            pull_request: progress.pull_request,
            workflow: progress.workflow.clone(),
        }
    }
}

/// What the comment should say next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Update {
    Show(Stage),
    /// The run finished, but no results arrived.
    NoResults,
}

impl Update {
    /// Label and explanation for a stage still without results.
    pub fn text(self) -> (&'static str, &'static str) {
        match self {
            Self::Show(Stage::Waiting) => (
                "waiting for approval",
                "Someone with write access needs to approve this run (pipeline link above).",
            ),
            Self::Show(Stage::Queued) => ("queued", "Waiting for the benchmark machine."),
            Self::Show(Stage::Running) => ("running", "Results appear here when it finishes."),
            Self::Show(Stage::Cancelled) => ("cancelled", "This run was stopped, for example by a newer push."),
            Self::Show(Stage::Declined) => ("declined", "This run was not approved."),
            Self::Show(Stage::Finished) | Self::NoResults => ("failed", "The run finished without results; see the pipeline."),
        }
    }

    fn is_final(self) -> bool {
        !matches!(self, Self::Show(Stage::Waiting | Stage::Queued | Stage::Running))
    }
}

#[derive(Debug)]
struct Run {
    pipeline: i64,
    shown: Option<Update>,
    finished_at: Option<i64>,
}

impl Run {
    fn is_final(&self) -> bool {
        self.shown.is_some_and(Update::is_final)
    }
}

#[derive(Debug, Default)]
pub struct Tracker {
    runs: BTreeMap<Key, Run>,
}

impl Tracker {
    /// What to post for `progress`, if anything. Call [`Self::posted`] once
    /// it has been posted. Feed observations oldest pipeline first.
    pub fn observe(&mut self, progress: &Progress, now: i64) -> Option<Update> {
        let key = Key::of(progress);
        let run = self.runs.get_mut(&key);
        let current = match run {
            // A newer pipeline is the one the comment is about.
            Some(run) if progress.pipeline < run.pipeline => return None,
            Some(run) if progress.pipeline == run.pipeline => Some(run),
            _ => None,
        };

        match progress.stage {
            Stage::Waiting | Stage::Queued | Stage::Running => {
                let wanted = Update::Show(progress.stage);
                match current {
                    Some(run) if run.is_final() || run.shown == Some(wanted) => None,
                    _ => Some(wanted),
                }
            }

            // Only worth saying about a run the comment already mentions.
            Stage::Cancelled | Stage::Declined => match current {
                Some(run) if run.shown.is_some() && !run.is_final() => Some(Update::Show(progress.stage)),
                _ => None,
            },

            Stage::Finished => match current {
                Some(run) if run.shown.is_some() && !run.is_final() => {
                    let finished_at = *run.finished_at.get_or_insert(now);
                    (now - finished_at >= RESULTS_GRACE_SECS).then_some(Update::NoResults)
                }
                _ => None,
            },
        }
    }

    pub fn posted(&mut self, progress: &Progress, update: Update) {
        let run = self.runs.entry(Key::of(progress)).or_insert(Run { pipeline: progress.pipeline, shown: None, finished_at: None });
        if run.pipeline != progress.pipeline {
            *run = Run { pipeline: progress.pipeline, shown: None, finished_at: None };
        }
        run.shown = Some(update);
    }

    /// A newer pipeline for the same comment exists: don't post older results over it.
    pub fn superseded(&self, key: &Key, pipeline: i64) -> bool {
        self.runs.get(key).is_some_and(|run| run.pipeline > pipeline)
    }

    /// Results for `pipeline` were posted.
    pub fn done(&mut self, key: Key, pipeline: i64) {
        self.runs.insert(key, Run { pipeline, shown: Some(Update::Show(Stage::Finished)), finished_at: None });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(pipeline: i64, stage: Stage) -> Progress {
        Progress {
            repo: "automerge/automerge".into(),
            repo_id: 1,
            pipeline,
            pull_request: 7,
            commit: "0123456789abcdef".into(),
            workflow: "bench".into(),
            stage,
        }
    }

    fn step(tracker: &mut Tracker, progress: &Progress, now: i64) -> Option<Update> {
        let update = tracker.observe(progress, now);
        if let Some(update) = update {
            tracker.posted(progress, update);
        }
        update
    }

    #[test]
    fn posts_each_stage_once() {
        let mut t = Tracker::default();
        assert_eq!(step(&mut t, &at(1, Stage::Queued), 0), Some(Update::Show(Stage::Queued)));
        assert_eq!(step(&mut t, &at(1, Stage::Queued), 15), None);
        assert_eq!(step(&mut t, &at(1, Stage::Running), 30), Some(Update::Show(Stage::Running)));
        assert_eq!(step(&mut t, &at(1, Stage::Running), 45), None);
    }

    #[test]
    fn results_end_the_run_and_older_results_never_cover_a_newer_run() {
        let mut t = Tracker::default();
        step(&mut t, &at(1, Stage::Running), 0);
        let key = Key::of(&at(1, Stage::Running));
        t.done(key.clone(), 1);
        assert_eq!(step(&mut t, &at(1, Stage::Finished), 500), None);

        step(&mut t, &at(2, Stage::Queued), 600);
        assert!(t.superseded(&key, 1));
        assert_eq!(step(&mut t, &at(1, Stage::Running), 610), None, "older pipeline ignored");
    }

    #[test]
    fn finished_without_results_is_reported_after_the_grace_period() {
        let mut t = Tracker::default();
        step(&mut t, &at(1, Stage::Running), 0);
        assert_eq!(step(&mut t, &at(1, Stage::Finished), 100), None);
        assert_eq!(step(&mut t, &at(1, Stage::Finished), 100 + RESULTS_GRACE_SECS), Some(Update::NoResults));
        assert_eq!(step(&mut t, &at(1, Stage::Finished), 1_000), None);
    }

    #[test]
    fn cancellation_only_for_runs_the_comment_mentions() {
        let mut t = Tracker::default();
        assert_eq!(step(&mut t, &at(1, Stage::Cancelled), 0), None);
        step(&mut t, &at(2, Stage::Running), 0);
        assert_eq!(step(&mut t, &at(2, Stage::Cancelled), 10), Some(Update::Show(Stage::Cancelled)));
        assert_eq!(step(&mut t, &at(2, Stage::Cancelled), 20), None);
    }

    #[test]
    fn untracked_finished_runs_are_left_alone_after_a_restart() {
        let mut t = Tracker::default();
        assert_eq!(step(&mut t, &at(1, Stage::Finished), 10_000), None);
    }
}
