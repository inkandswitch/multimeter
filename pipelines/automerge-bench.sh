# Automerge benchmark comparison, as Autometer runs it.
#
# Builds benchmark-battery at a base and a head commit (separate target
# directories: Cargo can mistake one revision's artifacts for the other's),
# runs each on the bench cores with Autometer's settings, and compares them.
# Everything goes to $MULTIMETER_RESULTS in the layout Autometer's sandbox
# produces, which the host's publisher validates and posts:
#
#   result.json      {"schema_version":1,"status":"succeeded"|"failed",...}
#   benchmark.log    build and run output
#   before.json  after.json  comparison.md  comparison.json
#   report/          graphs referenced by comparison.md
#   before-report/  after-report/
#
# What is compared, when the pipeline runs in the benchmarked repo itself:
#   pull request   head = the PR's commit; base = the target branch's tip
#                  (as Autometer: GitHub's `base.sha` at the time)
#   push           head = the pushed commit; base = the previous one
# Otherwise (manual runs, or another repo such as multimeter-smoke):
#   BENCH_BASE (default main) vs BENCH_HEAD (default main)
#
# Nightly (BENCH_MODE=nightly; cron or manual on the default branch): head is
# the default branch, base the previous night's stored results, so only head
# is built and run (the first night compares with head's parent). The new
# results are stored for the next night in the build caches, which only
# trusted runs (push, cron) can write: neither a pull request nor a manual
# run can alter the baseline.
#
# Environment (optional): BENCH_REPO (default automerge/automerge),
# BENCH_MODE, BENCH_BASE, BENCH_HEAD, TIER (fast), SAMPLES (30, as Autometer;
# nightly runs of the whole battery use fewer), FILTER, MULTIMETER_LANE.

results="${MULTIMETER_RESULTS:?MULTIMETER_RESULTS is not set (only the bench VM has a results directory)}"
tier="${TIER:-fast}"
samples="${SAMPLES:-30}"
case "$samples" in
  '' | *[!0-9]*) echo "SAMPLES must be a number, not $samples" >&2; exit 2 ;;
esac
filter=()
if [ -n "${FILTER:-}" ]; then filter=(--filter "$FILTER"); fi

lane="${MULTIMETER_LANE:-/var/lib/multimeter-work/agent/lanes/automerge-main}"
src="$lane/src"
export CARGO_HOME="$lane/cargo-home"
mkdir -p "$results" "$CARGO_HOME"
log="$results/benchmark.log"
: > "$log"

stage="setup"
finish() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    printf '{"schema_version":1,"status":"succeeded","error_summary":null}\n' > "$results/result.json"
  else
    jq -n --arg e "$stage failed (exit $status); see benchmark.log" \
      '{schema_version: 1, status: "failed", error_summary: $e}' > "$results/result.json"
    echo "multimeter: $stage failed; last lines of the log:" >&2
    tail -n 40 "$log" >&2
  fi
  rm -rf "${work:-}" "${bins:-}"
  git -C "$src" worktree prune 2>/dev/null || true
}
trap finish EXIT
# Stopped (cancelled, superseded, agent shutdown): bash would run the EXIT
# trap with status 0 and report success. Record it as interrupted instead.
trap 'stage="$stage (interrupted)"; exit 143' TERM INT HUP

repo="${BENCH_REPO:-automerge/automerge}"
event="${CI_PIPELINE_EVENT:-manual}"
ci_repo="${CI_REPO:-}"
if [ "${ci_repo,,}" != "${repo,,}" ]; then
  event=manual
fi

nightly=no
[ "${BENCH_MODE:-}" = nightly ] && nightly=yes
# A filtered run keeps its own baseline, never the full one.
store="$lane/nightly/$tier-$samples${FILTER:+-$(printf %s "$FILTER" | sha256sum | cut -c1-12)}.json"

case "$event" in
  pull_request)
    base_ref="refs/heads/${CI_COMMIT_TARGET_BRANCH:?}"
    head_ref="${CI_COMMIT_SHA:?}"
    ;;
  push)
    base_ref="${CI_PREV_COMMIT_SHA:?}"
    head_ref="${CI_COMMIT_SHA:?}"
    ;;
  cron)
    base_ref=""
    head_ref="${CI_COMMIT_SHA:?}"
    ;;
  *)
    base_ref="${BENCH_BASE:-main}"
    head_ref="${BENCH_HEAD:-main}"
    ;;
esac

stage="fetch"
if [ ! -d "$src/.git" ]; then
  git clone --quiet --no-checkout "https://github.com/$repo.git" "$src" >> "$log" 2>&1
fi
# A failed fetch must not fall through to an older FETCH_HEAD.
fetch() {
  git -C "$src" fetch --quiet --force "https://github.com/$repo.git" "$1" >> "$log" 2>&1 || return 1
  git -C "$src" rev-parse FETCH_HEAD
}
head="$(fetch "$head_ref")"
sides=(base head)
if [ "$nightly" = yes ] && previous="$(jq -er '.commit | select(test("^[0-9a-f]{40}$"))' "$store" 2>/dev/null)"; then
  base="$previous"
  base_ref="previous nightly"
  sides=(head)
elif [ "$nightly" = yes ]; then
  base="$(git -C "$src" rev-parse "$head^")"
  base_ref="parent; no previous nightly"
elif [ -n "$base_ref" ]; then
  base="$(fetch "$base_ref")"
else
  echo "multimeter: a $event run compares against the previous night: set BENCH_MODE=nightly" >&2
  exit 2
fi

echo "repo:  $repo"
echo "base:  $base ($base_ref)"
echo "head:  $head ($head_ref)"
echo "tier:  $tier${FILTER:+ (filter: $FILTER)}, samples $samples, warmups 3, iters 1"

work="$(mktemp -d)"
# Run from RAM, not the build cache (a virtiofs share in the VM).
shm=/dev/shm
if ! [ -w "$shm" ] || findmnt -no OPTIONS --target "$shm" | grep -qw noexec; then
  shm="${TMPDIR:-/tmp}"
fi
bins="$(mktemp -d -p "$shm" multimeter-bench.XXXXXX)"

for side in "${sides[@]}"; do
  sha="$base"
  [ "$side" = head ] && sha="$head"

  stage="build ($side)"
  echo "Building $side…"
  git -C "$src" worktree add --quiet --detach "$work/$side" "$sha" >> "$log" 2>&1
  CARGO_TARGET_DIR="$lane/target-$side" multimeter-build \
    cargo build --release --manifest-path "$work/$side/rust/Cargo.toml" -p benchmark-battery \
    >> "$log" 2>&1
  cp "$lane/target-$side/release/benchmark-battery" "$bins/$side"
done

if [ "${#sides[@]}" -eq 1 ]; then
  cp "$store" "$results/before.json"
fi

for side in "${sides[@]}"; do
  name=before sha="$base"
  if [ "$side" = head ]; then name=after sha="$head"; fi

  stage="benchmarks ($side)"
  echo "Running $side…"
  multimeter-bench "$bins/$side" run \
    --tier "$tier" "${filter[@]}" --sample-count "$samples" --warmup-count 3 --iters-per-sample 1 \
    --output "$results/$name.json" --report-dir "$results/$name-report" \
    >> "$log" 2>&1
  jq --arg c "$sha" '.commit = $c' "$results/$name.json" > "$work/$name.json"
  mv "$work/$name.json" "$results/$name.json"
done

stage="compare"
mkdir -p "$results/report"
{
  "$bins/head" compare "$results/before.json" "$results/after.json" \
    --format markdown --report-dir "$results/report" > "$results/comparison.md"
  # The report page lists every benchmark; the comment only those beyond noise.
  "$bins/head" compare "$results/before.json" "$results/after.json" --show-all \
    --format markdown --report-dir "$results/report" > "$results/comparison-all.md"
  "$bins/head" compare "$results/before.json" "$results/after.json" \
    --format json > "$results/comparison.json"
} 2>> "$log"

if [ "$nightly" = yes ]; then
  stage="store"
  mkdir -p "$(dirname "$store")"
  cp "$results/after.json" "$store.new"
  mv "$store.new" "$store"
fi

echo
echo "Done; the publisher posts the comparison."
