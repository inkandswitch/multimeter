//! The sticky PR comment. From Autometer's `src/report.rs`, with
//! multimeter's own marker so both bots can comment on the same PR while
//! they run side by side.

const LIMIT: usize = 60_000;

/// Hidden first line identifying our comment for one workflow on a PR.
pub fn marker(workflow: &str) -> String {
    let safe: String = workflow
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .collect();
    format!("<!-- multimeter:{safe} -->")
}

pub enum Status<'a> {
    Succeeded {
        /// The job's comparison.md.
        comparison: &'a str,
    },

    Failed {
        reason: &'a str,
    },

    /// Not finished yet: waiting for approval, queued, running, cancelled.
    Progress {
        label: &'a str,
        note: &'a str,
    },
}

pub struct Comment<'a> {
    pub marker: &'a str,
    pub title: &'a str,
    /// Short SHAs; base is reported by the job, head comes from Woodpecker.
    pub base: Option<&'a str>,
    pub head: &'a str,
    pub status: Status<'a>,
    /// Where the run's files were uploaded (no trailing slash).
    pub assets: Option<&'a str>,
    pub pipeline: &'a str,
}

impl Comment<'_> {
    pub fn render(&self) -> String {
        let mut body = format!("{}\n## {}\n\n", self.marker, self.title);
        if let Some(base) = self.base {
            body.push_str(&format!("Base: `{base}`  "));
        }
        body.push_str(&format!("Head: `{}`  ", self.head));
        match self.status {
            Status::Succeeded { .. } => body.push_str("Status: **succeeded**\n"),
            Status::Failed { .. } => body.push_str("Status: **failed**\n"),
            Status::Progress { label, .. } => body.push_str(&format!("Status: **{label}**\n")),
        }

        let links = match (self.assets, &self.status) {
            (Some(assets), Status::Succeeded { .. }) => format!(
                "\n[Full benchmark report]({assets}/index.html): graphs at full size · [logs]({assets}/benchmark.log) · [pipeline]({})\n",
                self.pipeline
            ),
            (Some(assets), Status::Failed { .. }) => {
                format!("\n[Logs]({assets}/benchmark.log) · [pipeline]({})\n", self.pipeline)
            }
            (_, Status::Progress { .. }) | (None, _) => format!("\n[Pipeline]({})\n", self.pipeline),
        };
        body.push_str(&links);

        match self.status {
            Status::Progress { note, .. } => {
                body.push_str(&format!("\n_{note}_\n"));
            }
            Status::Failed { reason } => {
                body.push_str("\n### Error\n\n");
                // Job-supplied text: keep it inert.
                body.push_str("```\n");
                body.push_str(&reason.replace("```", "'''"));
                body.push_str("\n```\n");
            }
            Status::Succeeded { comparison } => {
                body.push_str(
                    "\n_On this machine an unchanged commit differs by ~1–2% from run to run, \
                     and a few benchmarks are flagged faster or slower by chance in every run._\n\n",
                );
                let comparison = comparison
                    .strip_prefix("<!-- automerge-benchmark-battery:report -->")
                    .unwrap_or(comparison)
                    .trim();
                // comparison.md links its graphs as `series/…`, relative to
                // the report directory; they were uploaded beside it.
                let comparison = match self.assets {
                    Some(assets) => comparison.replace("](series/", &format!("]({assets}/series/")),
                    None => comparison.to_owned(),
                };
                body.push_str(&inert(&comparison, self.assets));
                body.push('\n');
            }
        }

        truncate(body)
    }
}

/// Job-produced Markdown, made harmless to post as the app: no `@mention`
/// notifies anyone, and no link or image points anywhere but our own bucket
/// (`assets`). A word joiner (U+2060, invisible) breaks each pattern.
fn inert(markdown: &str, assets: Option<&str>) -> String {
    const PLACEHOLDER: &str = "\u{0}assets\u{0}";
    let protected = match assets {
        Some(assets) => markdown.replace(PLACEHOLDER, "").replace(assets, PLACEHOLDER),
        None => markdown.replace(PLACEHOLDER, ""),
    };
    let neutral = protected
        .replace('@', "@\u{2060}")
        .replace("://", ":\u{2060}//")
        .replace("www.", "www\u{2060}.");
    match assets {
        Some(assets) => neutral.replace(PLACEHOLDER, assets),
        None => neutral,
    }
}

fn truncate(mut body: String) -> String {
    if body.len() > LIMIT {
        let mut boundary = LIMIT;
        while !body.is_char_boundary(boundary) {
            boundary -= 1;
        }
        body.truncate(boundary);
        body.push_str("\n\n_Report truncated; see the full benchmark report for all results._\n");
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comment<'a>(status: Status<'a>, marker: &'a str) -> Comment<'a> {
        Comment {
            marker,
            title: "Automerge benchmark battery",
            base: Some("75aac8a069af"),
            head: "0123456789ab",
            status,
            assets: Some("https://bucket.test/runs/1"),
            pipeline: "https://ci.test/repos/1/pipeline/2",
        }
    }

    #[test]
    fn success_links_graphs_to_the_uploaded_copies() {
        let m = marker("bench");
        let body = comment(Status::Succeeded { comparison: "| a | ![g](series/a.png) |" }, &m).render();
        assert!(body.starts_with("<!-- multimeter:bench -->\n"));
        assert!(body.contains("![g](https://bucket.test/runs/1/series/a.png)"));
        assert!(body.contains("[Full benchmark report](https://bucket.test/runs/1/index.html)"));
    }

    #[test]
    fn job_markdown_cannot_mention_or_link_elsewhere() {
        let m = marker("bench");
        let evil = "@inkandswitch/everyone see [here](https://evil.example) www.evil.example ![x](series/a.png)";
        let body = comment(Status::Succeeded { comparison: evil }, &m).render();
        assert!(!body.contains("@inkandswitch"));
        assert!(!body.contains("https://evil"));
        assert!(!body.contains("www.evil"));
        assert!(body.contains("![x](https://bucket.test/runs/1/series/a.png)"), "{body}");
        assert!(body.contains("[Full benchmark report](https://bucket.test/runs/1/index.html)"));
    }

    #[test]
    fn failure_reason_cannot_break_out_of_its_code_block() {
        let m = marker("bench");
        let body = comment(Status::Failed { reason: "x\n```\n@everyone [click](http://evil)" }, &m).render();
        assert_eq!(body.matches("```").count(), 2);
    }

    #[test]
    fn progress_shows_state_and_pipeline_only() {
        let m = marker("bench");
        let mut c = comment(Status::Progress { label: "running", note: "Results appear here when it finishes." }, &m);
        c.base = None;
        c.assets = None;
        let body = c.render();
        assert!(body.contains("Status: **running**"));
        assert!(body.contains("[Pipeline](https://ci.test/repos/1/pipeline/2)"));
        assert!(!body.contains("Base:"));
        assert!(!body.contains("Full benchmark report"));
    }

    #[test]
    fn marker_is_inert_for_any_workflow_name() {
        assert_eq!(marker("a --> <b>"), "<!-- multimeter:a______b_ -->");
    }

    #[test]
    fn truncates_on_a_character_boundary() {
        let m = marker("bench");
        let long = "é".repeat(40_000);
        let body = comment(Status::Succeeded { comparison: &long }, &m).render();
        assert!(body.contains("Report truncated"));
    }
}
