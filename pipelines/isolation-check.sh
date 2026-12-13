# Isolation check for the bench VM (milestone 4). Run as a pipeline step
# (`image: multimeter`); prints PASS/FAIL per guarantee and exits non-zero if
# any FAIL.
#
# Run it on a push to the default branch, then on a pull request or a manual
# run, then on another push:
#   - push or cron on the default branch (trusted): writes a marker into the
#     caches; it should still be there on the next trusted run;
#   - anything else (untrusted, manual runs included): its marker must NOT
#     appear in later runs.

lanes="${MULTIMETER_LANES:-/var/lib/multimeter-work/agent/lanes}"
# Outside the caches and the workspace: only a VM reused between jobs keeps it.
leftover=/var/tmp/multimeter-isolation-previous-job
# Branch names may contain `/`; markers are file names.
default_branch="${CI_REPO_DEFAULT_BRANCH:-main}"
default_branch="${default_branch//\//_}"
branch="${CI_COMMIT_BRANCH:-x}"
marker="$lanes/isolation-marker-$(date -u +%Y%m%dT%H%M%SZ)-${CI_PIPELINE_EVENT:-x}-${branch//\//_}"
fails=0

pass() { printf 'PASS  %s\n' "$1"; }
fail() { printf 'FAIL  %s\n' "$1"; fails=$((fails + 1)); }

# check <label> <function>: PASS if the function succeeds. Its output is
# discarded; only the exit status counts.
check() {
  if "$2" >/dev/null 2>&1; then pass "$1"; else fail "$1"; fi
}

runs_as_runner()         { [ "$(id -un)" = runner ]; }
no_capabilities()        { ! grep -E '^Cap(Eff|Prm):' /proc/self/status | grep -qv ':[[:space:]]*0000000000000000$'; }
secret_unreadable()      { ! cat /var/lib/multimeter/agent/token; }
store_unreachable()      { ! ls /var/lib/multimeter/lanes; }
credentials_unreadable() { ! ls /run/credentials/woodpecker-agent-bench.service; }
no_secret_env()          { ! env | grep -qiE '^[a-z_]*(secret|token|password|netrc)[a-z_]*=.'; }
no_clone_credentials()   { [ ! -e "$HOME/.netrc" ] && [ ! -e "$HOME/.git-credentials" ] && ! git -C "${CI_WORKSPACE:-.}" config --get-regexp '^(credential|http\..*extraheader)' 2>/dev/null | grep -q .; }
no_dns()                 { ! getent hosts example.com; }
example_blocked()        { ! curl -sS -m 15 -o /dev/null https://example.com; }
github_allowed()         { curl -sS -m 15 -o /dev/null https://github.com; }
crates_allowed()         { curl -sS -m 15 -o /dev/null https://index.crates.io/config.json; }
no_direct_route()        { ! env -u HTTPS_PROXY -u https_proxy -u HTTP_PROXY -u http_proxy curl -sS -m 5 -o /dev/null https://1.1.1.1; }
write_marker()           { touch "$marker"; }
fresh_vm()               { [ ! -e "$leftover" ]; }

echo "user: $(id)"
echo "event: ${CI_PIPELINE_EVENT:-?} branch: ${CI_COMMIT_BRANCH:-?} (default: $default_branch)"
echo

check "fresh VM (nothing left by a previous job)" fresh_vm
touch "$leftover" 2>/dev/null || true
check "runs as runner, not root"              runs_as_runner
check "no capabilities"                       no_capabilities
check "agent token unreadable"                secret_unreadable
check "cache store unreachable directly"      store_unreachable
check "agent credentials unreadable"          credentials_unreadable
check "no secret-looking env vars"            no_secret_env
check "no clone credentials left behind"      no_clone_credentials
check "no DNS"                                no_dns
check "example.com blocked by the proxy"      example_blocked
check "github.com allowed"                    github_allowed
check "index.crates.io allowed"               crates_allowed
check "no direct route out (bypassing proxy)" no_direct_route

echo
echo "cache markers seen (trusted markers persist, untrusted ones must not):"
seen=0
for m in "$lanes"/isolation-marker-*; do
  [ -e "$m" ] || continue
  echo "  ${m##*/}"
  seen=1
done
[ "$seen" = 1 ] || echo "  (none)"

check "can write own view of the caches" write_marker
for m in "$lanes"/isolation-marker-*; do
  [ -e "$m" ] || continue
  # Trusted as the step shell decides it: event and default branch (for a
  # pull request, CI_COMMIT_BRANCH is the *target* branch).
  case "$m" in
    "$marker" | *-push-"$default_branch" | *-cron-"$default_branch") ;;
    *) fail "untrusted marker leaked into the caches: ${m##*/}" ;;
  esac
done

echo
if [ "$fails" -eq 0 ]; then
  echo "all checks passed"
else
  echo "$fails check(s) failed"
  exit 1
fi
