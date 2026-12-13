# Dev-shell commands, in the same style as bedrock's.
#
#   MULTIMETER_TARGET      flake attribute / hostname. Default: `multimeter`.
#   MULTIMETER_HOST        SSH destination. Default: the target's
#                          `multimeter.deployHost` (see hosts/<name>.nix).
#   MULTIMETER_BUILD_HOST  Where deploys build the system:
#                            unset     this machine (default; keeps build load
#                                      off the benchmark host)
#                            remote    the target itself
#                            <dest>    any other SSH destination
#
# Run `menu` inside `nix develop` to list every command.
{ pkgs, cmd, deployHosts }:
let
  inherit (pkgs) lib;

  defaultTarget = "multimeter";

  git           = "${pkgs.git}/bin/git";
  nixos-rebuild = "${pkgs.nixos-rebuild}/bin/nixos-rebuild";
  ssh           = "${pkgs.openssh}/bin/ssh";

  hostNames = builtins.attrNames deployHosts;

  resolveHost = ''
    TARGET="''${MULTIMETER_TARGET:-${defaultTarget}}"
    case "$TARGET" in
      ${lib.concatStrings (lib.mapAttrsToList (name: dest: "${name}) DEFAULT_HOST=${lib.escapeShellArg dest} ;;\n      ") deployHosts)}*) echo "MULTIMETER_TARGET=$TARGET is not one of: ${lib.concatStringsSep " " hostNames}" >&2; exit 2 ;;
    esac
    HOST="''${MULTIMETER_HOST:-$DEFAULT_HOST}"
  '';

  # Every deployed system corresponds to a commit. Override with
  # MULTIMETER_ALLOW_DIRTY=1 in an emergency.
  requireClean = ''
    if [ -z "''${MULTIMETER_ALLOW_DIRTY:-}" ] && ! ${git} diff --quiet HEAD; then
      echo "Refusing to deploy: uncommitted changes to tracked files." >&2
      echo "Commit first, or set MULTIMETER_ALLOW_DIRTY=1 to override." >&2
      exit 1
    fi
  '';

  cpuCheck = pkgs.writeText "cpu-check.sh" ''
    set -u
    bench="$(cat /etc/multimeter/bench-cpus)"
    echo "bench (cfg): $bench"
    echo "nohz_full:   $(cat /sys/devices/system/cpu/nohz_full)"
    echo "cmdline:     $(tr ' ' '\n' < /proc/cmdline | grep -E 'irqaffinity|workqueue|nohz|rcu_nocbs' | tr '\n' ' ')"
    for s in system.slice user.slice ssh.slice multimeter.slice; do
      printf '%-17s %s\n' "$s" "$(systemctl show --property EffectiveCPUs --value "$s")"
    done
    echo "kvm:         $(ls /dev/kvm 2>/dev/null || echo missing), nested=$(cat /sys/module/kvm_*/parameters/nested 2>/dev/null)"
    echo
    lscpu --extended=CPU,CORE,SOCKET,ONLINE
    echo
    echo "threads on bench cores (expect only kernel threads, or a running benchmark):"
    ps -eLo psr=,comm= | awk -v set="$bench" '
      BEGIN {
        n = split(set, ranges, ",")
        for (i = 1; i <= n; i++) {
          m = split(ranges[i], b, "-")
          for (c = b[1]; c <= (m == 2 ? b[2] : b[1]); c++) on[c] = 1
        }
      }
      on[$1] { name = $0; sub(/^ *[0-9]+ +/, "", name); count[$1 " " name]++ }
      END { for (k in count) print count[k], k }
    ' | sort -k2,2n -k1,1nr
  '';

  rebuild = action: ''
    ${resolveHost}
    case "''${MULTIMETER_BUILD_HOST:-}" in
      "")     build_host=() ;                                  echo "Building locally" ;;
      remote) build_host=(--build-host "$HOST") ;              echo "Building on $HOST" ;;
      *)      build_host=(--build-host "$MULTIMETER_BUILD_HOST"); echo "Building on $MULTIMETER_BUILD_HOST" ;;
    esac
    ${nixos-rebuild} ${action} --flake ".#$TARGET" \
      --target-host "$HOST" \
      "''${build_host[@]}" \
      --sudo
  '';

  # The bench VM keeps its image across deploys (a restart would kill the
  # running job); boot the new one now if it is idle.
  refreshVm = ''
    if ${ssh} "$HOST" systemctl cat multimeter-vm-refresh.service > /dev/null 2>&1; then
      ${ssh} "$HOST" sudo systemctl start multimeter-vm-refresh.service
      ${ssh} "$HOST" sudo journalctl -o cat -n 5 -u multimeter-vm-refresh.service | grep -E '^(a job|bench VM)' | tail -1
    fi
  '';
in {
  "deploy"      = cmd "Build (locally by default), activate on the host, update the bootloader; restart an idle bench VM" (requireClean + rebuild "switch" + refreshVm);
  "deploy:dry"  = cmd "Build and show what activation on the host would change" (rebuild "dry-activate");
  "deploy:test" = cmd "Build + activate without updating the bootloader (reverts on reboot); restart an idle bench VM" (requireClean + rebuild "test" + refreshVm);

  "deploy:rollback" = cmd "Roll back to the previous generation" ''
    ${resolveHost}
    ${nixos-rebuild} switch --rollback --target-host "$HOST" --sudo
  '';

  "ui" = cmd "Print the dashboard URL (team-only, GitHub login via oauth2-proxy)" ''
    ${resolveHost}
    echo "https://$(${pkgs.nix}/bin/nix eval --raw ".#nixosConfigurations.$TARGET.config.multimeter.publicHostname")"
  '';

  # Not `status`: that is a fish builtin and shadows the command.
  "services" = cmd "Show the state of every multimeter service" ''
    ${resolveHost}
    ${ssh} "$HOST" bash -s <<'EOF'
    for unit in caddy oauth2-proxy woodpecker-server multimeter-config-extension \
                microvm@bench woodpecker-agent-bench multimeter-publisher tinyproxy sshd; do
      printf '  %-24s %s\n' "$unit" "$(systemctl is-active "$unit")"
    done
    systemctl --failed --no-pager
    systemctl list-timers multimeter-maintenance --no-pager
    EOF
  '';

  "logs:server" = cmd "Tail the Woodpecker server log" ''
    ${resolveHost}
    ${ssh} "$HOST" 'sudo journalctl -o cat -u woodpecker-server -f'
  '';

  # With the microVM the agent's log is the guest's console (its journal is
  # forwarded there); without it, the host unit.
  "logs:agent" = cmd "Tail the benchmark agent log (the bench VM's console, or the host agent)" ''
    ${resolveHost}
    ${ssh} "$HOST" 'sudo journalctl -o cat -u microvm@bench -u woodpecker-agent-bench -f'
  '';

  "logs:publisher" = cmd "Tail the publisher log (results, comments, Discord)" ''
    ${resolveHost}
    ${ssh} "$HOST" 'sudo journalctl -o cat -u multimeter-publisher -f'
  '';

  "job" = cmd "Show the running bench job's progress and the publisher's queue" ''
    ${resolveHost}
    ${ssh} "$HOST" bash -s <<'EOF'
    log=/var/lib/multimeter-work/vm/results/benchmark.log
    if sudo test -s "$log"; then
      echo "benchmarks started: $(sudo grep -c '^running ' "$log")"
      echo "current:            $(sudo grep '^running ' "$log" | tail -1 | cut -d' ' -f2-)"
    else
      echo "no benchmark output yet (idle, building, or not a bench job)"
    fi
    echo "waiting for the publisher: $(sudo find /var/lib/multimeter-publisher/spool -mindepth 1 -maxdepth 1 | wc -l)"
    EOF
  '';

  # Sent to `bash -s` on stdin: `ssh host '…'` would run in the user's login
  # shell, which may be fish or zsh.
  "cpu:check" = cmd "Show isolated cores, SMT siblings, KVM, and what runs on the bench cores" ''
    ${resolveHost}
    ${ssh} "$HOST" bash -s < ${cpuCheck}
  '';

  "shell" = cmd "Open an SSH session on the host" ''
    ${resolveHost}
    ${ssh} "$HOST"
  '';

  "update" = cmd "Update every flake input" "nix flake update";
}
