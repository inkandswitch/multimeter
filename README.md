# multimeter

A self-hosted NixOS machine that benchmarks several repos and posts the results on their pull requests. Automerge is the first user. One flake, set up the same way as [`bedrock`](https://github.com/inkandswitch/bedrock).

Goals, in order:

1. Clean, repeatable numbers.
2. Run untrusted PR code without it reaching secrets, the host or later runs.
3. Post results on the PR, as Autometer does today.

> [!NOTE]
> _Status: milestone 1._ The Woodpecker server and one benchmark agent run directly on the host, for trusted pipelines only (pushes to the default branch). PRs, the microVM, the egress proxy and the publisher come in later milestones; see [Roadmap](#roadmap).

## Architecture

Where milestone 1 is:

```mermaid
flowchart LR
  GH[GitHub] -- "webhook /api/hook" --> C["Caddy (TLS, P-384)"]
  Team -- "https" --> C
  C -- "/api/hook" --> WS["Woodpecker server<br/>127.0.0.1:8000"]
  C -- "everything else" --> OP["oauth2-proxy<br/>GitHub org check"] --> WS
  WS -- "gRPC 127.0.0.1:9000" --> AG["agent 'bench'<br/>local backend, 1 workflow"]
  AG -- "taskset" --> B["benchmark on<br/>isolated cores"]
```

Where it is going: the agent moves into a microVM that is reset after every job, reaches the network only through an allowlist proxy, and writes raw results to a share that a trusted publisher on the host turns into the PR comment. The publisher is the only thing that holds the GitHub App key and the Spaces keys.

## Files

| File | Purpose |
| --- | --- |
| `flake.nix` | Inputs; one `nixosConfiguration` per entry in `hosts`; dev shell |
| `hosts/multimeter.nix` | Per-host values: DNS, CPU split, Woodpecker admins and orgs |
| `modules/options.nix` | The `multimeter.*` options: the only things that differ between hosts |
| `modules/common.nix` | Accounts, post-quantum SSH, Caddy, firewall |
| `modules/dashboard.nix` | oauth2-proxy in front of the Woodpecker dashboard (team-only) |
| `modules/cpu.nix` | Housekeeping/bench core split (cgroups), quiet system, journal cap (host and VM) |
| `modules/woodpecker.nix` | Woodpecker server; runs the agent on the host unless the VM is on |
| `modules/agent.nix` | The `bench` agent (host or VM): local backend, one workflow, `multimeter-build` / `multimeter-bench` pin helpers |
| `modules/vm.nix`, `vm/bench.nix` | Milestone 3: the bench microVM (cloud-hypervisor via microvm.nix), host side and guest |
| `modules/toolchains.nix` | Pinned toolchains on the agent's `PATH` (Rust 1.90 for Automerge) and benchmark commands |
| `modules/maintenance.nix` | Nix GC, store optimisation and fstrim, only while idle |
| `modules/secrets.nix` | sops-nix with post-quantum age keys |
| `modules/nix.nix` | Nix daemon settings (no automatic GC) |
| `modules/accounts.nix`, `home.nix` | Team accounts and SSH keys, from bedrock |
| `modules/digitalocean.nix`, `disk-config.nix`, `hardware-configuration.nix` | DigitalOcean platform, disk layout (with a bounded work partition), hardware |
| `nix/commands.nix` | Dev-shell commands (`menu` lists them) |
| `modules/pipelines.nix`, `services/config-extension/` | Projects own their pipelines, multimeter owns the rules: a loopback Rust service answers Woodpecker's config extension (exclusive) with each project's `.woodpecker/` from its **default branch**, checked and normalised |
| `repos/<name>.nix` | The repos multimeter serves (anything else gets no pipelines) |
| `examples/` | Example project pipelines and the rules they must follow |
| `nix/multimeter-step-shell.sh` | The step shell: drops job steps to an unprivileged user and mounts the build caches read-write only for trusted runs |
| `pipelines/automerge-noise.sh`, `pipelines/isolation-check.sh` | The noise baseline and isolation checks (installed as `multimeter-noise-automerge`, `multimeter-isolation-check`) |
| `.sops.yaml`, `secrets/multimeter.yaml` | Secret recipients; encrypted secrets |

## Clean runs

The machine is split into _housekeeping_ cores and _bench_ cores (`multimeter.cpu`; on the current 4-vCPU droplet, `0` and `1-3`):

```
┌── housekeeping (0) ───────────┐┌── bench (1-3) ───────────────────┐
│ IRQs, kernel workqueues       ││ only the current job: its build  │
│ every system and user service ││ (all cores), then the measured   │
│ Woodpecker server, Caddy, sshd││ binary (taskset)                 │
│                               ││ later: the microVM's vCPUs       │
└───────────────────────────────┘└──────────────────────────────────┘
          multimeter.slice (the agent, later the VM) may use both
```

- systemd fences `system.slice`, `user.slice` and `ssh.slice` onto the housekeeping cores (`AllowedCPUs`), and its default `CPUAffinity` is the housekeeping set. Only the agent's `multimeter.slice` may use the bench cores.
- IRQs and unbound kernel workqueues stay on housekeeping (`irqaffinity`, `workqueue.unbound_cpus`). The bench cores get `nohz_full` and `rcu_nocbs`.
- The agent process stays on the housekeeping core; its cgroup (`multimeter.slice`) allows every core. A job step runs `multimeter-build <cmd>` to compile on every core and `multimeter-bench <cmd>` to measure on the bench cores. Only one job runs at a time, so nothing competes for the bench cores while it measures.
- Not `isolcpus`: it removes the bench cores from load balancing, so a build would pile onto a single core.
- Nothing wakes on a timer during a run. fstrim, logrotate and auto-upgrade are off. Nix GC, store optimisation and fstrim run from `multimeter-maintenance`, which stops the agent first and only runs while it is idle.
- The journal is capped at 1 GB. The CPU governor is `performance` where the hardware has one.
- One workflow at a time on the whole machine (`WOODPECKER_MAX_WORKFLOWS=1`).
- DigitalOcean doesn't expose hyperthread siblings (every vCPU reports its own core), so whether a bench vCPU shares a physical core with core 0 is unknown. The milestone 2 noise baseline measures it.

Check the host with `cpu:check` in the dev shell: it shows the kernel settings, the CPU layout, KVM, and every thread on a bench core.

## Cryptography

Following the Dec 2026 NSA PQC advisory, nothing we control uses Ed25519, X25519 or P-256 on its own:

| Where | What |
| --- | --- |
| SSH | ML-KEM-768 hybrid key exchange only. ML-DSA-44 hybrid or P-384 host and user keys (same as bedrock) |
| TLS | Let's Encrypt certificate with a P-384 key (`key_type p384`); the whole chain is P-384 / SHA-384 (`YE1`). Key exchange negotiates hybrid `X25519MLKEM768` |
| Secrets | sops with hybrid ML-KEM-768 + X25519 age keys (`age1pq1…`). sops 3.13 and sops-nix support them |
| Team access to the dashboard | HTTPS (above) through oauth2-proxy; admin access over SSH. No Tailscale (WireGuard is plain X25519) |
| Agent ↔ server | Loopback only. No network hop to protect |

Outside our control: Woodpecker signs config-extension requests with Ed25519 (used on loopback, from milestone 4), the GitHub App authenticates with RS256 JWTs, and GitHub webhooks use HMAC-SHA256.

## Setup

### 1. Droplet

Create a DigitalOcean CPU-Optimized droplet in `nyc3` (next to the Spaces bucket) with Ubuntu, and check that it can run the microVM later:

```sh
ls -l /dev/kvm; grep -cE 'vmx|svm' /proc/cpuinfo; cat /sys/module/kvm_*/parameters/nested
```

Set `multimeter.cpu` in `hosts/multimeter.nix` to match its vCPU count, keeping SMT siblings (`lscpu --extended`) on the same side of the split. Point `multimeter.publicHostname`'s DNS at it.

### 2. Secrets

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

4. Create the [GitHub OAuth app](https://github.com/settings/applications/new) used by Woodpecker and oauth2-proxy:
   - Homepage URL: `https://<publicHostname>`
   - Redirect URIs (GitHub matches them exactly; leave wildcard matching off):
     - `https://<publicHostname>/oauth2/callback` (oauth2-proxy)
     - `https://<publicHostname>/authorize` (Woodpecker)
   - Put its client ID in `multimeter.github.oauthClientId` (it's public).

5. Create the encrypted file and `git add` it (flakes ignore untracked files):

   ```sh
   sops secrets/multimeter.yaml
   ```

   ```yaml
   woodpecker:
     github-secret: "<OAuth client secret>"
   ```

The agent's token is in sops too (`woodpecker/agent-token`). Create it once in Woodpecker (Settings → Agents → Add agent) and revoke it there. The server has no shared agent secret, so no other agent can register.

### 3. Install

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

`MULTIMETER_HOST` overrides the SSH destination for any command; `MULTIMETER_BUILD_HOST` can also name another machine to build on.

### 4. Woodpecker

1. Open `https://<publicHostname>` (`ui` prints it) and log in with GitHub: once for oauth2-proxy, then Woodpecker's "Sign in". Who gets in is `multimeter.dashboard` (one GitHub org, plus a username allowlist); orgs that restrict OAuth apps must approve the app first.
2. Activate the repo, then in its settings:
   - Pull requests: on.
   - Approval: _pull request from forked repository_ (the server default). PRs from the repo's own branches, which only people with write access can push, run on their own, as with Autometer; fork PRs wait until someone with write access approves them. Add logins under _allowed users_ for teammates who work from forks.
   - Cancel previous pipelines: _pull request_ (the server default).
   - Timeout: up to 300 minutes for the `big` tier.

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

### Operating it

**Deploys and running jobs.** A deploy never restarts the bench VM: a new VM image takes effect with the next job (the VM reboots after every job). The publisher and config extension restart without harm. But a deploy that changes the **Woodpecker server** (its settings in `modules/woodpecker.nix`, a Woodpecker update) restarts it, and the agent in the VM gives up the running job: deploy those between jobs (`job` shows whether one runs).

**Where things are, on the host:**

| What | Where |
| --- | --- |
| A running job's output | `/var/lib/multimeter-work/vm/results/` (`benchmark.log`; RAM, emptied before every job) |
| Results waiting for the publisher | `/var/lib/multimeter-publisher/spool/<time>/` (`files/`, `vm.json`); dropped after 6 h of failures |
| Build caches (trusted runs write them) | `/var/lib/multimeter-work/vm/lanes/` |
| Nightly baselines and history | `…/lanes/automerge-main/nightly/<tier>-<samples>.json`; `/var/lib/multimeter-publisher/history/` |
| Reports, graphs, trend pages | Spaces `multimeter-artifacts`: `runs/<repo>/<pipeline>/<time>/index.html`, `history/<repo>/<workflow>/index.html` |
| The VM's console (agent, step-shell errors) | `journalctl -u microvm@bench` |

**Common fixes:**

- A PR has no comment: `logs:publisher`. "no workflow on agent(s) … candidates" explains a job that couldn't be matched; "will retry" a network or service problem.
- A step fails before running anything (exit 127): `journalctl -u microvm@bench | grep multimeter-step` has the step shell's reason.
- The VM is stuck or should pick up a new image now: `sudo systemctl restart microvm@bench` when `job` shows nothing running.
- Maintenance (GC, store optimisation, fstrim) runs daily in a quiet hour, pausing Woodpecker's queue while it works: `systemctl list-timers multimeter-maintenance`.

## Roadmap

- [x] 1. Machine: host, isolated cores, quiet system, Woodpecker server + agent on the host, smoke pipeline on the default branch
- [x] 2. Noise baseline: the same commit as base and head about 10 times. Measure false positives (benchmarks flagged faster/slower with no code change) and the spread of changes; Autometer's "N hidden as noise" is not a noise measure on its own, since it also hides real small changes
- [x] 3. microVM: agent in `microvm.nix` with pinned vCPUs; repeat the baseline
- [x] 4. Isolation: VM reset per job (`WOODPECKER_AGENT_SINGLE_WORKFLOW`), egress allowlist proxy, approval gating, pipelines from multimeter's config extension
- [ ] 5. Publisher: Spaces, sticky comment and checks, beside the current Autometer _(working on Automerge PRs; still to come: a few PRs side by side, the `compare` series fix merged)_
- [ ] 6. `big` tier: nightly cron and manual runs _(nightly run and trend page built; first nights pending)_
- [ ] 7. Switch over from Autometer; add a second repo
- [ ] 8. Optional: `/bench` and `/bigbench` comment triggers

## Noise baseline (milestone 2)

`multimeter-noise-automerge` builds Automerge's `benchmark-battery` once, then runs it twice per round on the bench cores ("base" and "head") with Autometer's settings and compares the pair. Same code on both sides, so anything flagged `faster` or `slower` is a false positive.

1. The `noise` pipeline lives in the running repo's `.woodpecker/` (see `examples/multimeter-smoke/`), which must be listed in `repos/`.
2. Raise that repo's timeout in Woodpecker (ten fast-tier rounds take over half an hour).
3. _Run pipeline_ with optional variables `AUTOMERGE_REF` (default `main`), `ROUNDS` (10), `TIER` (`fast`), `FILTER`, `ASLR` (`on`).

It prints one line per round (faster, slower, noise, same, median and max |change|) and a list of benchmarks that were flagged. Full results (per-round `*-compare.json` with every benchmark) stay in the build caches: on the host under `/var/lib/multimeter-work/vm/lanes/automerge-main/noise/<time>/` with the microVM, `/var/lib/multimeter-work/agent/lanes/…` without.

### The noise bar

Measured 2026-12-12 in the microVM (`idle=poll`), Automerge `75aac8a`, fast tier, 10 rounds, Autometer's settings (30 samples, 3 warmups):

| | Per round (~50 benchmarks) |
| --- | --- |
| Median \|change\| | 1.3% (0.8–2.5%) |
| Flagged with no code change | 5.5 on average (3–9) |
| …of which always flagged | 3: `fragments/incremental_load_50_edits/{signed,unsigned}`, `typing/single_char_100_bulk_incremental_load` (series benchmarks: `compare`'s series rule has no threshold) |
| …of which `build/build_big_paste` | 6 rounds in 10 (address-space layout; see ASLR) |
| …the rest, scattered | ~2 per round, no benchmark more than 4 times in 10 |
| CPU steal | 20–40 ms per ~170 s round |

So a single run on an unchanged commit flags about 5–6 benchmarks. Three of them are a `compare` rule problem, not measurement noise; fixing that rule leaves ~2–3, about what the statistical test's own error rate predicts. A typical benchmark's run-to-run difference is ~1–2%. The publisher's comment should say so, rather than present every flag as a regression.

## The bench microVM (milestone 3)

Off by default. `multimeter.vm.enable = true;` in `hosts/<name>.nix` moves the agent from the host into a cloud-hypervisor microVM:

- vCPU _i_ is pinned to host CPU _i_, so the guest has the same housekeeping/bench split and the same `multimeter-build` / `multimeter-bench` helpers.
- Guest memory (`multimeter.vm.memoryMiB`, default 5 GiB) is backed by hugepages reserved at boot.
- The guest boots with `idle=poll` (`multimeter.vm.idle`, default `poll`; `haltpoll` is being evaluated because `poll` keeps the droplet at 100% CPU even between jobs). Without it, idle vCPUs halt and are woken through two hypervisors (our VM is nested in DigitalOcean's), and the A/A noise was about 3× the bare host's. With it, the noise matches the host's; benchmarks run about 25% slower, consistently.
- The guest boots from its own read-only store image with a tmpfs root. From the host it gets the agent token (read-only), `/var/lib/multimeter-work/vm/lanes` (build caches), the job's results directory (a host tmpfs, collected for the publisher after every job) and a scratch disk for workspaces and pull requests' overlays (`multimeter.vm.scratchMiB`, recreated empty before every boot).
- The agent runs one job and powers the guest off; `microvm@bench` boots a fresh one.
- Network: a tap to the host, no NAT and no DNS. The guest may reach Woodpecker's gRPC port and the egress proxy (an allowlist of hosts) and nothing else.

Rerun the noise baseline after switching; it should match the bare-host numbers within noise.

## Running untrusted code (milestone 4)

Pull requests stay **off** until all of this is in place and the fork tests pass.

| Guarantee | How |
| --- | --- |
| A PR can't change what runs | Pipelines are read from the project's default branch, never from the PR (like `pull_request_target`), and checked against multimeter's rules: `image: multimeter` only, no plugins/services/secrets, no `CI_*`/proxy/`PATH` overrides, `$` escaped. Lint locally with `multimeter-config-extension --check .woodpecker/*.yaml` |
| Job code can't touch the agent or its token | In the VM the agent is root; every step goes through the `multimeter` step shell and runs as `runner` with no capabilities. Plain `bash` is not on the agent's `PATH` |
| PRs can't poison later runs | The VM is fresh for every job. Build caches are read-write only for push and cron runs on the default branch; everything else, manual runs included (their variables can choose what gets built), sees them through an overlay that is discarded |
| No exfiltration | The VM has no route out and no DNS; it reaches GitHub, crates.io and npm over HTTPS through an allowlist proxy on the host (`multimeter.vm.egressAllow`) |
| No secrets inside | The VM holds only the agent token (root-only); GitHub App and Spaces keys stay with the host publisher |

`isolation` (see `examples/multimeter-smoke/`) checks the job-side guarantees from inside a job.

Private repos aren't supported yet: the extension reads pipelines anonymously.

## The publisher (milestone 5)

Posts benchmark results to pull requests, like Autometer, as the GitHub App [`inkandswitch-multimeter`](https://github.com/apps/inkandswitch-multimeter). Graphs and full reports go to Spaces (`multimeter.publisher` in `hosts/<name>.nix`; keys in sops).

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
    P->>G: create or update the PR comment
```

- The VM holds no secret and the job never says which PR it belongs to: Woodpecker's record of which agent ran what, and when, decides. A job can't post to another PR.
- Results are hostile input. Only Autometer's file names are accepted, as plain files within size limits; only real PNGs and the fixed top-level files are uploaded, and HTML/SVG on the bucket are always generated by the publisher (sanitised as in Autometer).
- A PR's own code runs in its job, so it can still falsify _its own_ numbers. Autometer has the same limit.
- Each PR gets one comment per workflow, marked `<!-- multimeter:<workflow> -->`, so it never touches Autometer's, and a `multimeter / <workflow>` check (`multimeter.publisher.commentWorkflows`, default `bench`). Both show the run's state before results arrive: waiting for approval, queued, running (the check's spinner), cancelled or declined; a run that finishes without results says so after three minutes. Woodpecker's own `ci/woodpecker/…` status stays alongside (a static dot while pending: commit statuses have no "in progress").
- Manual and push runs are uploaded and logged (`journalctl -u multimeter-publisher`), not commented.
- History (`multimeter.publisher.historyWorkflows`, default `nightly`): each successful nightly run adds a point per benchmark (kept on the host, about a year), and the trend page `history/<repo>/<workflow>/index.html` on Spaces shows each benchmark's graph, latest value and change against the previous run and a week earlier.
- Discord (`multimeter.publisher.discord`; webhook in sops as `discord/webhook`): a run waiting for approval, a run that failed or produced no results, and PR results with benchmarks flagged slower. Counts and links only, never text from the job, and never a mention.

`multimeter-smoke`'s `bench` pipeline compares Automerge's `main` with itself: open a PR there to see a comment. Pick a single manual pipeline with the run variable `PIPELINE` (`bench`, `noise`, `isolation`).
