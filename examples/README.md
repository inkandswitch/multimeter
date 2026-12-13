# Example pipelines

Projects keep their pipelines in `.woodpecker/*.yaml`. multimeter reads them
from the project's **default branch** (never from a pull request) and checks
them against its rules before Woodpecker sees them
(`services/config-extension/src/policy.rs`):

- every step uses `image: multimeter` (the step shell);
- only these keys: top level `when`, `steps`, `skip_clone`, `depends_on`,
  `runs_on`, `labels` (only `lane: bench`, added if missing); per step `name`,
  `image`, `commands`, `environment`, `when`, `depends_on`, `failure`;
- no plugins, services, custom clone, secrets, anchors, aliases or tags;
- `environment` may not set `CI_*`, `WOODPECKER*`, `*_PROXY`, `PATH`, `HOME`,
  `LD_*`, `GIT_*` and similar;
- `${...}` substitution only in `when`, and only `CI_REPO`,
  `CI_REPO_DEFAULT_BRANCH`, `CI_REPO_NAME`, `CI_REPO_OWNER`. Elsewhere `$` is
  passed through to the shell unchanged.

`multimeter-smoke/` holds the pipelines for `expede/multimeter-smoke`, and
`automerge/` those for `automerge/automerge`; copy a directory's
`.woodpecker/` into its repo.
