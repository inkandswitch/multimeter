# multimeter: the shell for pipeline steps (`image: multimeter`).
#
# Woodpecker's local backend runs a step as `<shell> -e -c <script>` with the
# agent's privileges (and probes the shell first with `<shell> -c <test>`).
# Inside the bench VM the agent is root, so this wrapper prepares the step and
# then drops to the unprivileged `runner` user before any job code runs:
#
#   - its own mount namespace, in which the build caches appear at
#     $MULTIMETER_LANES:
#       trusted runs (push or cron on the default branch): the cache store
#         itself, read-write. Not manual runs: their variables can choose
#         what gets built (BENCH_HEAD…), and a cache must never hold the
#         output of code that didn't come through the default branch;
#       anything else: an overlay on the store whose writes stay in this
#         job's directory and vanish with the VM;
#   - clone credentials removed: Woodpecker hands the clone step the GitHub
#     token of whoever activated the repo (full `repo` scope) and the clone
#     writes it to $HOME/.netrc; it must never reach job code;
#   - the workspace and home handed to `runner`;
#   - no capabilities (dropped with root), no-new-privs.
#
# "Trusted" comes from CI_* variables. They are only trustworthy because
# pipelines come from multimeter's config extension, not from the repo.
#
# Until it drops to `runner` this runs as root, in an environment that
# includes manual-run variables. So bash runs in privileged mode (`-p`, on
# the shebang: it ignores BASH_ENV, ENV, SHELLOPTS, BASHOPTS and exported
# functions), commands come from the Nix-provided front of PATH, and
# nothing here takes a decision from a variable a user can set.
#
# Where the agent is not root (on the host, trusted runs only) it just runs
# bash.

if [ "$(id -u)" -ne 0 ]; then
  exec bash "$@"
fi

runner=runner
store=/var/lib/multimeter/lanes
lanes=/var/lib/multimeter-work/agent/lanes

# Woodpecker hides a step shell's error output when it fails, so every
# failure is also logged (guest journal, forwarded to the host's
# `journalctl -u microvm@bench`).
die() {
  echo "multimeter: $*" >&2
  logger -t multimeter-step -- "$*" 2>/dev/null || true
  exit 127
}

# Re-run once inside a private mount namespace: this script by its real path
# (never a PATH lookup) under this bash, marked by an argument that only this
# re-run passes (Woodpecker's arguments are `-e -c <script>`).
if [ "${1:-}" != --in-namespace ]; then
  self="$(readlink -f -- "${BASH_SOURCE[0]}")"
  [ -x "$self" ] || die "cannot find the step shell itself (${BASH_SOURCE[0]})"
  if ! err="$(unshare --mount --propagation private -- true 2>&1)"; then
    die "cannot create a mount namespace: $err"
  fi
  exec unshare --mount --propagation private -- "$BASH" -p "$self" --in-namespace "$@"
fi
shift

# multimeter.vm.idle = "poll-in-jobs": while a job that measures runs, the
# listed vCPUs poll instead of halting (halting through the nested hypervisor
# adds noise); between jobs the next VM boots able to sleep again. The
# pipeline opts in with MULTIMETER_MEASURE=1. Not a security decision: a job
# can only make its own run busier or noisier.
if [ -e /etc/multimeter/poll-in-jobs ] && [ "${MULTIMETER_MEASURE:-}" = 1 ]; then
  read -r cpus < /etc/multimeter/poll-in-jobs || true
  for range in ${cpus//,/ }; do
    case "$range" in
      *[!0-9-]* | '') continue ;;
    esac
    for ((cpu = ${range%-*}; cpu <= ${range#*-}; cpu++)); do
      for state in /sys/devices/system/cpu/cpu"$cpu"/cpuidle/state[1-9]*/disable; do
        if [ -w "$state" ]; then echo 1 > "$state"; fi
      done
    done
  done
fi

if [ -n "${CI_WORKSPACE:-}" ]; then
  trusted=no
  case "${CI_PIPELINE_EVENT:-}" in
    push | cron)
      if [ -n "${CI_COMMIT_BRANCH:-}" ] && [ "$CI_COMMIT_BRANCH" = "${CI_REPO_DEFAULT_BRANCH:-}" ]; then
        trusted=yes
      fi
      ;;
  esac

  base="$(dirname "$CI_WORKSPACE")"
  mkdir -p "$lanes"
  if [ "$trusted" = yes ]; then
    mount --bind "$store" "$lanes"
  else
    # Kept beside (not inside) the workspace. The merged top directory takes
    # its owner and mode from the upper layer, so give it the store's; the
    # work dir is overlayfs' own and stays root-only.
    mkdir -p "$base/.lanes-upper" "$base/.lanes-work"
    chown --reference="$store" "$base/.lanes-upper"
    chmod --reference="$store" "$base/.lanes-upper"
    chmod 0700 "$base/.lanes-work"
    if ! mount -t overlay overlay \
         -o "lowerdir=$store,upperdir=$base/.lanes-upper,workdir=$base/.lanes-work" "$lanes"; then
      echo "multimeter: cache overlay unavailable; this run starts with an empty cache" >&2
      mount -t tmpfs -o mode=0755 tmpfs "$lanes"
      chown "$runner:$runner" "$lanes"
    fi
  fi

  # Clone credentials (see top). Removed before `runner` gets the home dir.
  if [ -n "${HOME:-}" ] && [ "$HOME" != / ]; then
    rm -f "$HOME/.netrc" "$HOME/_netrc" "$HOME/.git-credentials"
  fi

  # The agent (root) created these; the job needs to own them.
  chmod 0711 "$base"
  chown -R "$runner:$runner" "$CI_WORKSPACE"
  if [ -n "${HOME:-}" ] && [ "$HOME" != / ] && [ -d "$HOME" ]; then
    chown -R "$runner:$runner" "$HOME"
  fi
  echo "multimeter: step runs as $runner; caches $( [ "$trusted" = yes ] && echo read-write || echo "read-only (overlay)")" >&2
fi

unset CI_NETRC_MACHINE CI_NETRC_USERNAME CI_NETRC_PASSWORD

# Switching from root to `runner` clears every capability, and no-new-privs
# stops the job regaining any through setuid or file-capability binaries.
# (Combined with the switch, setpriv's --bounding-set/--inh-caps failed in
# the VM with exit 127, its privilege-error code; they add nothing here.)
drop=(setpriv --reuid="$runner" --regid="$runner" --init-groups --no-new-privs --)
if ! err="$("${drop[@]}" true 2>&1)"; then
  # Our own privileges, to see which capability or restriction is missing.
  state="$(grep -E '^(Uid|Gid|Cap(Inh|Prm|Eff|Bnd|Amb)|NoNewPrivs|Seccomp|Seccomp_filters):' /proc/self/status | tr -s '\t\n' '  ')"
  die "cannot switch to $runner: $err [$state]"
fi
exec "${drop[@]}" bash "$@"
