# Maintenance that must never overlap a benchmark: Nix GC, store
# optimisation, fstrim.
#
# An hourly timer checks whether a day has passed since the last successful
# run and whether no job is running. If so, it keeps new jobs from starting,
# does the work, and lets them run again. Queued jobs wait for it.
#
#   agent in the microVM (multimeter.vm.enable): pause Woodpecker's queue
#     (admin API), check again that nothing runs, maintain, resume;
#   agent on the host: stop the agent unit if it is idle (its cgroup holds
#     only the agent itself), maintain, start it again. A job could start in
#     the moment between the check and the stop; it would be cut short.
{ config, lib, pkgs, ... }:
let
  cfg       = config.multimeter;
  agentUnit = "woodpecker-agent-bench.service";
  stamp     = "/var/lib/multimeter/maintenance.stamp";
  api       = "http://127.0.0.1:${toString cfg.internal.woodpeckerPort}/api/queue";

  hold = if cfg.vm.enable then ''
    token="$(cat "$CREDENTIALS_DIRECTORY/woodpecker-token")"
    queue() { curl -sf -H "Authorization: Bearer $token" "$@"; }
    running() { queue ${api}/info | jq -e '.stats.running_count'; }

    if [ "$(running)" -gt 0 ]; then
      echo "a job is running; trying again next hour"
      exit 0
    fi
    queue -X POST ${api}/pause
    trap 'queue -X POST ${api}/resume' EXIT
    # One may have started just before the pause.
    if [ "$(running)" -gt 0 ]; then
      echo "a job started; trying again next hour"
      exit 0
    fi
  '' else ''
    cgroup="$(systemctl show --property ControlGroup --value ${agentUnit})"
    if [ -n "$cgroup" ] && [ "$(wc -l < "/sys/fs/cgroup$cgroup/cgroup.procs")" -gt 1 ]; then
      echo "agent busy; trying again next hour"
      exit 0
    fi
    systemctl stop ${agentUnit}
    trap 'systemctl start ${agentUnit}' EXIT
  '';
in {
  systemd.services.multimeter-maintenance = {
    description = "Nix GC, store optimisation and fstrim, only while no benchmark runs";
    path = [ pkgs.coreutils pkgs.curl pkgs.jq pkgs.nix pkgs.systemd pkgs.util-linux ];
    serviceConfig = {
      Type = "oneshot";
      Nice = 10;
    } // lib.optionalAttrs cfg.vm.enable {
      LoadCredential = [ "woodpecker-token:${config.sops.secrets."woodpecker/api-token".path}" ];
    };
    script = ''
      set -euo pipefail

      if [ -e ${stamp} ] && [ $(( $(date +%s) - $(stat -c %Y ${stamp}) )) -lt 86400 ]; then
        exit 0
      fi

      ${hold}

      nix-collect-garbage --delete-older-than 30d
      nix-store --optimise
      fstrim --all --verbose

      install -d -m 0700 "$(dirname ${stamp})"
      touch ${stamp}
    '';
  };

  systemd.timers.multimeter-maintenance = {
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnCalendar = "hourly";
      Persistent = true;
    };
  };
}
