# multimeter

A self-hosted NixOS machine that benchmarks several repos and posts the results on their pull requests. One flake, set up the same way as [`bedrock`](https://github.com/inkandswitch/bedrock).

Goals, in order:

1. Clean, repeatable numbers.
2. Run untrusted PR code without it reaching secrets, the host or later runs.
3. Post results on the PR: a comment with graphs and a full report, and a check.

## Architecture

```mermaid
flowchart LR
  GH[GitHub] -- "webhook /api/hook" --> C["Caddy (TLS, P-384)"]
  Team -- "https" --> C
  C -- "/api/hook" --> WS["Woodpecker server"]
  C -- "everything else" --> OP["oauth2-proxy<br/>GitHub org check"] --> WS
  WS -- "pipelines?" --> CE["config extension<br/>(default branch, rules)"]
  WS -- "gRPC" --> VM["bench microVM<br/>fresh per job"]
  VM -- "HTTPS via allowlist proxy" --> Net[GitHub, crates.io, npm]
  VM -- "results share" --> P["publisher<br/>(holds the keys)"]
  P --> Spaces[(Spaces)]
  P --> GH
  P --> Discord
```

Each job runs in a microVM that is reset after every job and reaches the network only through an allowlist proxy. It writes raw results to a share; the publisher on the host, the only part holding the GitHub App, Spaces and Discord keys, turns them into the PR comment, check and reports.

## Files

| File | Purpose |
| --- | --- |
| `flake.nix` | Inputs; one `nixosConfiguration` per entry in `hosts`; dev shell |
| `hosts/multimeter.nix` | Per-host values: DNS, CPU split, VM, publisher, Woodpecker admins and orgs |
| `modules/options.nix` | The `multimeter.*` options shared by the modules |
| `modules/common.nix` | Imports, post-quantum SSH, Caddy, firewall |
| `modules/dashboard.nix` | oauth2-proxy in front of the Woodpecker dashboard (team-only) |
| `modules/cpu.nix` | Housekeeping/bench core split (cgroups), quiet system, journal cap (host and VM) |
| `modules/woodpecker.nix` | Woodpecker server; the agent's token; runs the agent on the host when the VM is off |
| `modules/agent.nix`, `nix/multimeter-step-shell.sh` | The `bench` agent (host or VM) and the step shell that runs job steps as an unprivileged user |
| `modules/vm.nix`, `vm/bench.nix` | The bench microVM (cloud-hypervisor via microvm.nix), host side and guest |
| `modules/pipelines.nix`, `services/config-extension/` | Projects own their pipelines, multimeter owns the rules: Woodpecker's config extension serves each project's `.woodpecker/` from its **default branch**, checked and normalised |
| `modules/publisher.nix`, `services/publisher/` | Posts results: PR comments and checks, reports on Spaces, Discord, trend pages |
| `modules/toolchains.nix`, `pipelines/` | Pinned toolchains on the agent's `PATH` and the job commands (`multimeter-bench-automerge`, `multimeter-noise-automerge`, `multimeter-isolation-check`) |
| `modules/maintenance.nix` | Nix GC, store optimisation and fstrim, only while no job runs |
| `modules/secrets.nix`, `.sops.yaml`, `secrets/multimeter.yaml` | sops-nix with post-quantum age keys; recipients; encrypted secrets |
| `modules/nix.nix` | Nix daemon settings (no automatic GC) |
| `modules/accounts.nix`, `home.nix` | Team accounts and SSH keys, from bedrock |
| `modules/digitalocean.nix`, `disk-config.nix`, `hardware-configuration.nix` | DigitalOcean platform, disk layout (with a bounded work partition), hardware |
| `nix/commands.nix` | Dev-shell commands (`menu` lists them) |
| `nix/woodpecker-agent-flush-logs.patch` | Agent fix: send queued log lines before a single-workflow exit |
| `repos/<name>.nix` | The repos multimeter serves (anything else gets no pipelines) |
| `examples/` | Example project pipelines and the rules they must follow |

## Clean runs

The machine is split into _housekeeping_ cores and _bench_ cores (`multimeter.cpu`; on the 4-vCPU droplet, `0` and `1-3`):

```
┌── housekeeping (0) ───────────┐┌── bench (1-3) ───────────────────┐
│ IRQs, kernel workqueues       ││ only the current job: its build  │
│ every system and user service ││ (all cores), then the measured   │
│ Woodpecker, Caddy, publisher  ││ binary (taskset)                 │
└───────────────────────────────┘└──────────────────────────────────┘
       multimeter.slice (the bench VM's vCPUs) may use both
```

- systemd fences `system.slice`, `user.slice` and `ssh.slice` onto the housekeeping cores (`AllowedCPUs`), and its default `CPUAffinity` is the housekeeping set. Only `multimeter.slice` may use the bench cores.
- IRQs and unbound kernel workqueues stay on housekeeping (`irqaffinity`, `workqueue.unbound_cpus`). The bench cores get `nohz_full` and `rcu_nocbs`.
- A job step runs `multimeter-build <cmd>` to compile on every core and `multimeter-bench <cmd>` to measure on the bench cores. Only one job runs at a time (`WOODPECKER_MAX_WORKFLOWS=1`), so nothing competes for the bench cores while it measures.
- Not `isolcpus`: it removes the bench cores from load balancing, so a build would pile onto a single core.
- Nothing wakes on a timer during a run. fstrim, logrotate and auto-upgrade are off; Nix GC, store optimisation and fstrim run from `multimeter-maintenance`, only while no job runs.
- The journal is capped at 1 GB. The CPU governor is `performance` where the hardware has one.
- DigitalOcean doesn't expose hyperthread siblings (every vCPU reports its own core), so whether a bench vCPU shares a physical core with core 0 is unknown; the noise measurement below includes whatever effect that has.

Check the host with `cpu:check` in the dev shell: it shows the kernel settings, the CPU layout, KVM, and every thread on a bench core.

## Cryptography

Following the Dec 2026 NSA PQC advisory, nothing we control uses Ed25519, X25519 or P-256 on its own:

| Where | What |
| --- | --- |
| SSH | ML-KEM-768 hybrid key exchange only. ML-DSA-44 hybrid or P-384 host and user keys (same as bedrock) |
| TLS | Let's Encrypt certificate with a P-384 key (`key_type p384`); the whole chain is P-384 / SHA-384 (`YE1`). Key exchange negotiates hybrid `X25519MLKEM768` |
| Secrets | sops with hybrid ML-KEM-768 + X25519 age keys (`age1pq1…`). sops 3.13 and sops-nix support them |
| Outgoing TLS from the publisher | rustls with aws-lc: hybrid post-quantum key exchange where the server supports it |
| Team access to the dashboard | HTTPS (above) through oauth2-proxy; admin access over SSH. No Tailscale (WireGuard is plain X25519) |
| Agent ↔ server | The VM's private link to the host only |

Outside our control: Woodpecker signs config-extension requests with Ed25519 (on loopback), the GitHub App authenticates with RS256 JWTs, and GitHub webhooks use HMAC-SHA256.

## Setup

### 1. Droplet

Create a DigitalOcean CPU-Optimized droplet with Ubuntu, in the same region as the Spaces bucket, and check that it supports nested KVM:

```sh
ls -l /dev/kvm; grep -cE 'vmx|svm' /proc/cpuinfo; cat /sys/module/kvm_*/parameters/nested
```

Set `multimeter.cpu` in `hosts/multimeter.nix` to match its vCPU count. Point `multimeter.publicHostname`'s DNS at it.

### 2. Accounts and keys

1. **GitHub OAuth app** ([new](https://github.com/settings/applications/new)), used by Woodpecker and oauth2-proxy:
   - Homepage URL: `https://<publicHostname>`
   - Redirect URIs (GitHub matches them exactly; leave wildcard matching off): `https://<publicHostname>/oauth2/callback` (oauth2-proxy) and `https://<publicHostname>/authorize` (Woodpecker)
   - Its client ID goes in `multimeter.github.oauthClientId` (it's public).
2. **GitHub App** ([new](https://github.com/settings/apps/new)), which posts comments and checks: webhook off; repository permissions Checks: read and write, Contents: read, Pull requests: read and write; installable on any account. Its App ID goes in `multimeter.publisher.githubAppId`; generate a private key (it is the app's signing key). Install it on each repo multimeter serves.
3. **Spaces bucket** for reports (file listing restricted, standard storage) and an access key limited to that bucket (read/write/delete). Bucket and region go in `multimeter.publisher.spaces`.
4. **Discord webhook** (optional): channel settings → Integrations → Webhooks; set `multimeter.publisher.discord = true`.

### 3. Secrets

Run these in `nix develop`. age 1.4 makes post-quantum hybrid keys by default.

1. Make your own key, once, outside the repo:

   ```sh
   umask 077; mkdir -p ~/.config/sops/age
   age-keygen -o ~/.config/sops/age/keys.txt
   ```

2. Make the host's key, outside the repo. It is uploaded during provisioning and never committed:

   ```sh
   age-keygen -o ~/multimeter-host-key.txt
   ```

3. Put both public keys (the `age1pq1…` lines printed by `age-keygen`) in `.sops.yaml`.

4. Create `secrets/multimeter.yaml` with `sops` and `git add` it (flakes ignore untracked files). To set a value without an editor, from the clipboard: `wl-paste -n | jq -Rs . | sops set --value-stdin secrets/multimeter.yaml '["key"]["path"]'`.

   ```yaml
   woodpecker:
     github-secret: "<OAuth app client secret>"
     agent-token: "<Woodpecker → Settings → Agents → Add agent>"
     api-token: "<Woodpecker → User settings → CLI & API (an admin's token)>"
   github-app:
     private-key: |
       -----BEGIN RSA PRIVATE KEY-----
       …
   spaces:
     access-key: "<Access Key ID>"
     secret-key: "<Secret Key>"
   discord:
     webhook: "<webhook URL, if multimeter.publisher.discord>"
   ```

   The agent token and API token exist only once Woodpecker runs: add them after the first install and deploy again. The server has no shared agent secret, so no other agent can register.

### 4. Install

`nixos-anywhere` erases the disk; it is only for the first install.

```sh
mkdir -p /tmp/mm-extra/var/lib/sops-nix
install -m 0400 ~/multimeter-host-key.txt /tmp/mm-extra/var/lib/sops-nix/key.txt

nix run github:nix-community/nixos-anywhere -- \
  --flake .#multimeter \
  --extra-files /tmp/mm-extra \
  root@<droplet-ip>

rm -rf /tmp/mm-extra
```

Set `multimeter.deployHost` in `hosts/multimeter.nix` to the droplet's address (the public name once DNS points at it). After that, deploy with the dev shell:

```sh
nix develop
deploy                              # build here, activate on the host
MULTIMETER_BUILD_HOST=remote deploy # build on the host instead
```

`MULTIMETER_HOST` overrides the SSH destination for any command; `MULTIMETER_BUILD_HOST` can also name another machine to build on. The VM's hugepages are reserved at boot: reboot once after the first install.

### 5. Woodpecker

1. Open `https://<publicHostname>` (`ui` prints it) and log in with GitHub: once for oauth2-proxy, then Woodpecker's "Sign in". Who gets in is `multimeter.dashboard` (one GitHub org, plus a username allowlist); orgs that restrict OAuth apps must approve the app first.
2. Add the repo to `repos/` and deploy, then activate it in Woodpecker. In its settings:
   - Pull requests: on.
   - Approval: _pull request from forked repository_ (the server default). PRs from the repo's own branches, which only people with write access can push, run on their own; fork PRs wait until someone with write access approves them. Add logins under _allowed users_ for teammates who work from forks.
   - Cancel previous pipelines: _pull request_ (the server default).
   - Timeout: 300 minutes (`multimeter.woodpecker.maxTimeoutMinutes`, the most the server allows), for nightly runs of the whole battery.
   - For nightly runs, a cron named `nightly` on the default branch.

## Day to day

| Command | What it does |
| --- | --- |
| `deploy`, `deploy:test`, `deploy:dry`, `deploy:rollback` | `nixos-rebuild` against `deployHost`. Builds locally; `MULTIMETER_BUILD_HOST=remote` builds on the host, any other value names a build machine. `deploy` refuses uncommitted changes |
| `ui` | Print the dashboard URL |
| `services` | Service states, failed units, maintenance timer (not `status`: a fish builtin) |
| `logs:server`, `logs:agent` | Follow the Woodpecker server log, or the agent's (the bench VM's console) |
| `logs:publisher` | Follow the publisher: results, comments, checks, Discord |
| `job` | The running bench job's progress (benchmarks started, current one) and results waiting for the publisher |
| `cpu:check` | Kernel settings, slice CPU fences, CPU layout, KVM, threads on the bench cores |
| `shell` | SSH to the host |

`nix flake check` builds the host's system closure. It fails until `secrets/multimeter.yaml` exists.

Manual runs: _Run pipeline_ with the variable `PIPELINE` set to the pipeline's name (`bench`, `nightly`, `noise`, `isolation`) runs only that one.

### Operating it

**Deploys and running jobs.** A deploy never restarts the bench VM: a new VM image takes effect with the next job (the VM reboots after every job). The publisher and config extension restart without harm. A deploy that changes the **Woodpecker server** (its settings in `modules/woodpecker.nix`, a Woodpecker update) restarts it, and the agent in the VM gives up the running job: deploy those between jobs (`job` shows whether one runs).

**Where things are, on the host:**

| What | Where |
| --- | --- |
| A running job's output | `/var/lib/multimeter-work/vm/results/` (`benchmark.log`; RAM, emptied before every job) |
| Results waiting for the publisher | `/var/lib/multimeter-publisher/spool/<time>/` (`files/`, `vm.json`); dropped after 6 h of failures |
| Build caches (trusted runs write them) | `/var/lib/multimeter-work/vm/lanes/` |
| Nightly baselines and history | `…/lanes/automerge-main/nightly/<tier>-<samples>.json`; `/var/lib/multimeter-publisher/history/` |
| Reports, graphs, trend pages | Spaces: `runs/<repo>/<pipeline>/<time>/index.html`, `history/<repo>/<workflow>/index.html` |
| The VM's console (agent, step-shell errors) | `journalctl -u microvm@bench` |

**Common fixes:**

- A PR has no comment: `logs:publisher`. "no workflow on agent(s) … candidates" explains a job that couldn't be matched; "will retry" a network or service problem.
- A step fails before running anything (exit 127): `journalctl -u microvm@bench | grep multimeter-step` has the step shell's reason.
- A deploy keeps a running job's VM: the VM after the job boots the new image. `deploy` restarts an idle VM right away (`multimeter-vm-refresh`, which holds the queue while it does). Don't restart `microvm@bench` by hand while a job runs: that kills the job. For a stuck VM: `sudo systemctl restart microvm@bench`.
- Maintenance (GC, store optimisation, fstrim) runs daily in a quiet hour, pausing Woodpecker's queue while it works: `systemctl list-timers multimeter-maintenance`.

## Measuring noise

`multimeter-noise-automerge` builds Automerge's `benchmark-battery` once, then runs it twice per round on the bench cores ("base" and "head", 30 samples, 3 warmups) and compares the pair. Same code on both sides, so anything flagged `faster` or `slower` is a false positive.

Run the `noise` pipeline (_Run pipeline_ with `PIPELINE=noise`; see `examples/multimeter-smoke/`) with optional variables `AUTOMERGE_REF` (default `main`), `ROUNDS` (10), `TIER` (`fast`), `FILTER`, `ASLR` (`on`). Ten fast-tier rounds take about half an hour. It prints one line per round (faster, slower, noise, same, median and max |change|, CPU steal) and the benchmarks that were flagged; the per-round results stay in the build caches under `…/lanes/automerge-main/noise/<time>/`.

### The noise bar

In the bench VM (`poll`; `poll-in-jobs` measured the same), Automerge `75aac8a`, fast tier, 10 rounds:

| | Per round (~50 benchmarks) |
| --- | --- |
| Median \|change\| | 1.3% (0.8–2.5%) |
| Flagged with no code change | 5.5 on average (3–9) |
| …of which always flagged | 3 series benchmarks: `compare` flags a series whenever its total changes at all |
| …of which `build/build_big_paste` | 6 rounds in 10 (address-space layout) |
| …the rest, scattered | ~2 per round, no benchmark more than 4 times in 10 |
| CPU steal | 20–40 ms per ~170 s round |

A typical benchmark's run-to-run difference is ~1–2%, and a few benchmarks are flagged by chance in every run; PR comments say so.

## The bench microVM

`multimeter.vm.enable` moves the agent from the host into a cloud-hypervisor microVM:

- vCPU _i_ is pinned to host CPU _i_, so the guest has the same housekeeping/bench split and the same `multimeter-build` / `multimeter-bench` helpers.
- Guest memory (`multimeter.vm.memoryMiB`, default 5 GiB) is backed by hugepages reserved at boot.
- Idle vCPUs (`multimeter.vm.idle`): halting exits to the hypervisor, and our VM is nested in DigitalOcean's, so a halted vCPU wakes slowly and unevenly: with `halt` or `haltpoll` the A/A noise is about 3× the bare host's. With `poll-in-jobs` (the default) idle vCPUs spin while a job that measures runs (its pipeline sets `MULTIMETER_MEASURE: "1"`), which matches the bare host's noise; other jobs, and the VM between jobs, sleep. `multimeter.vm.pollHousekeeping = false` leaves the housekeeping cores out. Benchmarks run consistently ~20% slower than with halting vCPUs. `poll` spins always, keeping the droplet's CPUs at 100%.
- The guest boots from its own read-only store image with a tmpfs root. From the host it gets the agent token (read-only), the build caches, the job's results directory (a host tmpfs, collected for the publisher after every job) and a scratch disk for workspaces and pull requests' overlays (`multimeter.vm.scratchMiB`, recreated empty before every boot).
- The agent runs one job and powers the guest off; `microvm@bench` boots a fresh one.
- Network: a tap to the host, no NAT and no DNS. The guest may reach Woodpecker's gRPC port and the egress proxy (an allowlist of hosts) and nothing else.

After changing VM settings, rerun the noise measurement.

## Running untrusted code

| Guarantee | How |
| --- | --- |
| A PR can't change what runs | Pipelines are read from the project's default branch, never from the PR (like `pull_request_target`), and checked against multimeter's rules: `image: multimeter` only, no plugins/services/secrets, no `CI_*`/proxy/`PATH` overrides, no `$` in keys, `$` escaped in values. Lint locally with `multimeter-config-extension --check .woodpecker/*.yaml` |
| Job code can't touch the agent or its token | In the VM the agent is root; every step goes through the `multimeter` step shell (bash in privileged mode, so manual-run variables can't inject code) and runs as `runner` with no capabilities. Plain `bash` is not on the agent's `PATH` |
| PRs can't poison later runs | The VM is fresh for every job. Build caches are read-write only for push and cron runs on the default branch; everything else, manual runs included (their variables can choose what gets built), sees them through an overlay that is discarded |
| No exfiltration | The VM has no route out and no DNS; it reaches GitHub, crates.io and npm over HTTPS through an allowlist proxy on the host (`multimeter.vm.egressAllow`) |
| No secrets inside | The VM holds only the agent token (root-only); the GitHub App, Spaces and Discord keys stay with the host publisher |

`isolation` (see `examples/multimeter-smoke/`) checks the job-side guarantees from inside a job.

Only public repos: the extension reads pipelines anonymously.

## The publisher

Posts benchmark results to pull requests as the GitHub App [`inkandswitch-multimeter`](https://github.com/apps/inkandswitch-multimeter). Graphs and full reports go to Spaces (`multimeter.publisher` in `hosts/<name>.nix`; keys in sops).

```mermaid
sequenceDiagram
    participant J as bench job (VM)
    participant H as host (microvm@bench)
    participant P as multimeter-publisher
    participant W as Woodpecker
    participant S as Spaces
    participant G as GitHub
    J->>J: multimeter-bench-automerge → $MULTIMETER_RESULTS
    J->>H: VM powers off
    H->>P: spool/<time>/ (files/ + vm.json: boot and stop times)
    P->>W: which workflow did our agent run in that window?
    W-->>P: repo, pipeline, PR, commit
    P->>P: validate files (names, sizes, no links, JSON shape)
    P->>S: report page, real PNGs, logs, JSON (public files)
    P->>G: create or update the PR comment and check
```

- The VM holds no secret and the job never says which PR it belongs to: Woodpecker's record of which agent ran what, and when, decides. A job can't post to another PR.
- Results are hostile input. Only known file names are accepted, as plain files within size limits; only real PNGs and the fixed top-level files are uploaded, and HTML/SVG on the bucket are always generated by the publisher. Text from the job is made inert in the comment (no mentions, no links outside the bucket).
- A PR's own code runs in its job, so it can still falsify _its own_ numbers.
- Each PR gets one comment per workflow, marked `<!-- multimeter:<workflow> -->`, and a `multimeter / <workflow>` check (`multimeter.publisher.commentWorkflows`, default `bench`). Both show the run's state before results arrive: waiting for approval, queued, running (the check's spinner), cancelled or declined; a run that finishes without results says so after three minutes. Woodpecker's own `ci/woodpecker/…` status stays alongside (a static dot while pending: commit statuses have no "in progress").
- Manual and push runs are uploaded and logged (`logs:publisher`), not commented.
- History (`multimeter.publisher.historyWorkflows`, default `nightly`): each successful scheduled run adds a point per benchmark (kept on the host, about a year), and the trend page `history/<repo>/<workflow>/index.html` on Spaces shows each benchmark's graph, latest value and change against the previous run and a week earlier.
- Discord (`multimeter.publisher.discord`; webhook in sops as `discord/webhook`): a run waiting for approval, a run that failed or produced no results, and PR or nightly results with benchmarks flagged slower. Counts and links only, never text from the job, and never a mention.

`multimeter-smoke`'s `bench` pipeline compares Automerge's `main` with itself: open a PR there to see a comment.
