# A/A noise baseline for Automerge's benchmark battery.
#
# Builds benchmark-battery once at AUTOMERGE_REF, then for each round runs it
# twice ("base" and "head") on the bench cores and compares the pair with the
# same settings Autometer uses. The code is identical, so every benchmark
# flagged `faster` or `slower` is a false positive; the spread of the changes
# shows how noisy the machine is.
#
# Environment (optional; Woodpecker passes manual-run variables through):
#   AUTOMERGE_REF  branch, tag or SHA   (default: main)
#   ROUNDS         base/head pairs      (default: 10)
#   TIER           benchmark tier       (default: fast)
#   FILTER         only benchmarks whose name contains this (default: all)
#   ASLR           `off` runs the benchmark process without address-space
#                  randomisation (setarch -R; that process only)  (default: on)
#   MULTIMETER_LANE  state directory    (default: the host's automerge-main lane)
#
# Benchmark output goes to files, not stdout, so the live log stays quiet
# while measuring. Everything is kept on the host under $lane/noise/<time>/.

ref="${AUTOMERGE_REF:-main}"
rounds="${ROUNDS:-10}"
tier="${TIER:-fast}"
filter=()
if [ -n "${FILTER:-}" ]; then filter=(--filter "$FILTER"); fi

aslr="${ASLR:-on}"
layout=()
case "$aslr" in
  on)  ;;
  off) layout=(setarch "$(uname -m)" --addr-no-randomize) ;;
  *)   echo "ASLR must be on or off, not $aslr" >&2; exit 2 ;;
esac

lane="${MULTIMETER_LANE:-/var/lib/multimeter-work/agent/lanes/automerge-main}"
src="$lane/src"
out="$lane/noise/$(date -u +%Y%m%dT%H%M%SZ)"
export CARGO_HOME="$lane/cargo-home"
export CARGO_TARGET_DIR="$lane/target"
mkdir -p "$out" "$CARGO_HOME"

if [ ! -d "$src/.git" ]; then
  git clone --quiet https://github.com/automerge/automerge.git "$src"
fi
git -C "$src" fetch --quiet --force origin "$ref"
git -C "$src" checkout --quiet --force --detach FETCH_HEAD
git -C "$src" clean --quiet -fdx
sha="$(git -C "$src" rev-parse HEAD)"

{
  echo "automerge:  $sha ($ref)"
  echo "tier:       $tier${FILTER:+ (filter: $FILTER)}, rounds: $rounds, samples 30, warmups 3, iters 1, aslr $aslr"
  echo "date:       $(date -u +%FT%TZ)"
  echo "kernel:     $(uname -r)"
  echo "cpu:        $(lscpu | sed -n 's/^Model name: *//p')"
  echo "bench cpus: $(cat /etc/multimeter/bench-cpus 2>/dev/null || echo unknown)"
  echo "cmdline:    $(cat /proc/cmdline)"
  echo "cpuidle:    $(cat /sys/devices/system/cpu/cpuidle/current_driver 2>/dev/null || echo none) ($(cat /sys/devices/system/cpu/cpuidle/current_governor_ro 2>/dev/null || echo -)); halt disabled: cpu0 $(cat /sys/devices/system/cpu/cpu0/cpuidle/state1/disable 2>/dev/null || echo -), cpu1 $(cat /sys/devices/system/cpu/cpu1/cpuidle/state1/disable 2>/dev/null || echo -)"
  echo "rustc:      $(rustc --version)"
  echo "results:    $out"
} | tee "$out/meta.txt"

cd "$src" || exit 1
echo
echo "Building benchmark-battery (log: $out/build.log)"
build_started=$(date +%s)
if ! multimeter-build cargo build --release --manifest-path rust/Cargo.toml -p benchmark-battery \
     > "$out/build.log" 2>&1; then
  tail -n 50 "$out/build.log"
  exit 1
fi
echo "Built in $(( $(date +%s) - build_started ))s"

# Run from a tmpfs copy, not the build cache (a virtiofs share in the VM),
# so code pages never come over the share while measuring.
shm=/dev/shm
if ! [ -w "$shm" ] || findmnt -no OPTIONS --target "$shm" | grep -qw noexec; then
  shm="${TMPDIR:-/tmp}" # in the VM this is RAM too (tmpfs root)
fi
run_dir="$(mktemp -d -p "$shm" multimeter-noise.XXXXXX)"
trap 'rm -rf "$run_dir"' EXIT
cp "$CARGO_TARGET_DIR/release/benchmark-battery" "$run_dir/"
bin="$run_dir/benchmark-battery"

# Steal time on the bench CPUs, in ms: time a vCPU was runnable but the
# hypervisor underneath ran something else. ~0 on the host; in the VM it
# shows nested scheduling getting in the way.
bench_cpus="$(cat /etc/multimeter/bench-cpus 2>/dev/null || echo 0)"
steal() {
  awk -v set="$bench_cpus" '
    BEGIN {
      n = split(set, ranges, ",")
      for (i = 1; i <= n; i++) {
        m = split(ranges[i], b, "-")
        for (c = b[1]; c <= (m == 2 ? b[2] : b[1]); c++) on["cpu" c] = 1
      }
    }
    on[$1] { s += $9 }
    END { print s * 10 }' /proc/stat
}

# shellcheck disable=SC2016 # jq programs, not shell
summary='
  def abs: if . < 0 then -. else . end;
  [.entries[] | .status] as $s
  | [.entries[] | (.change_percent // .total_change_percent // empty) | abs] | sort as $d
  | [ $round,
      ($s | map(select(. == "faster")) | length),
      ($s | map(select(. == "slower")) | length),
      ($s | map(select(. == "noise"))  | length),
      ($s | map(select(. == "same"))   | length),
      (if ($d | length) > 0 then ($d[($d | length / 2 | floor)] * 100 | round / 100) else 0 end),
      (if ($d | length) > 0 then ($d[-1] * 100 | round / 100) else 0 end) ]
  | @tsv'

echo
printf 'round\tfaster\tslower\tnoise\tsame\tmed|Δ|%%\tmax|Δ|%%\tsecs\tsteal ms\n'
for i in $(seq 1 "$rounds"); do
  round_started=$(date +%s)
  steal_before=$(steal)
  for side in base head; do
    multimeter-bench "${layout[@]}" "$bin" run \
      --tier "$tier" "${filter[@]}" --sample-count 30 --warmup-count 3 --iters-per-sample 1 \
      --output "$out/$i-$side.json" --report-dir "$out/$i-$side-report" \
      > "$out/$i-$side.log" 2>&1
  done
  "$bin" compare "$out/$i-base.json" "$out/$i-head.json" --format json --show-all \
    > "$out/$i-compare.json"
  printf '%s\t%s\t%s\n' \
    "$(jq -r --arg round "$i" "$summary" "$out/$i-compare.json")" \
    "$(( $(date +%s) - round_started ))" \
    "$(( $(steal) - steal_before ))"
done

echo
echo "False positives (flagged faster/slower) across all rounds:"
# shellcheck disable=SC2016
jq -rs '
  [.[] | .entries[] | select(.status == "faster" or .status == "slower") | .name]
  | group_by(.) | map({name: .[0], rounds: length}) | sort_by(-.rounds)
  | if length == 0 then "  none" else .[] | "  \(.rounds)×  \(.name)" end' \
  "$out"/*-compare.json | tee "$out/false-positives.txt"
