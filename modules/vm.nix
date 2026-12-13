# The bench microVM: cloud-hypervisor via microvm.nix.
#
#   host (housekeeping core 0)                 guest `bench` (vm/bench.nix)
#   ────────────────────────────               ──────────────────────────────
#   microvm@bench (user `microvm`,             own kernel, tmpfs root,
#     multimeter.slice)                        read-only erofs /nix/store
#     vCPU i ──pinned──▶ host CPU i            same core split as the host
#   tap vm-bench 10.42.0.1/30  ◀──────────▶    10.42.0.2, no DNS, no route out
#     :9000 Woodpecker gRPC                    agent (root) → :9000
#     :3128 egress proxy (allowlist) ◀──────── git, cargo, npm via HTTPS_PROXY
#   /var/lib/multimeter/agent   ──ro share──▶  agent token (root-only)
#   /var/lib/multimeter-work/vm/lanes ─share─▶ build caches; steps see them
#                                              only via the step shell
#   /var/lib/multimeter-work/vm/scratch.img ──▶ the guest's /var/lib/multimeter-work
#     (ext4, recreated empty every boot)       (workspaces, PR overlays)
#   /var/lib/multimeter-work/vm/results ◀─────  this job's results
#     (tmpfs) ─▶ publisher spool on power-off   ($MULTIMETER_RESULTS)
#
# The agent runs one job, then powers the guest off; `microvm@` restarts it
# from a clean image (tmpfs root, read-only store).
#
# Steps run as `runner` through the step shell (agent.nix); only trusted runs
# write the caches. Not yet: pipelines from the config extension, which is
# what makes "trusted" (CI_* variables) and `image: multimeter` enforceable.
{ config, inputs, lib, pkgs, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.multimeter;

  tap     = "vm-bench";
  hostIp  = "10.42.0.1";
  guestIp = "10.42.0.2";
  mac     = "02:4d:4d:00:00:01";

  lanes     = "/var/lib/multimeter-work/vm/lanes";
  results   = "/var/lib/multimeter-work/vm/results";
  scratch   = "/var/lib/multimeter-work/vm/scratch/scratch.img";
  runnerUid = 2000; # owns the caches on the share; `runner` in the guest
  proxyPort = 3128;

  # Egress allowlist: exact host names, matched as POSIX EREs by tinyproxy.
  egressFilter = pkgs.writeText "multimeter-egress-allow" (lib.concatMapStrings
    (host: "^" + lib.escapeRegex host + "$\n")
    cfg.vm.egressAllow);

  # "0,1-3" → [ 0 1 2 3 ]
  expand = list: lib.concatMap
    (range:
      let bounds = map lib.toInt (lib.splitString "-" range);
      in if lib.length bounds == 1 then bounds else lib.range (lib.head bounds) (lib.last bounds))
    (lib.splitString "," list);

  cpus = lib.sort lib.lessThan (expand cfg.internal.allCpus);

  # vCPU i runs only on host CPU i, so the guest sees the same
  # housekeeping/bench split as the host and reuses cpu.nix unchanged.
  affinity = "affinity=[" + lib.concatMapStringsSep "," (c: "${toString c}@[${toString c}]") cpus + "]";

  # Before every boot (as root): the agent token (a copy of sops' file, which
  # is a symlink into /run), an empty results directory, the boot time.
  beforeBoot = pkgs.writeShellApplication {
    name = "multimeter-vm-before-boot";
    runtimeInputs = [ pkgs.coreutils pkgs.findutils ];
    text = ''
      install -m 0400 -o root -g root \
        ${config.sops.secrets."woodpecker/agent-token".path} ${cfg.internal.agentToken}

      # Whatever is here was not collected (the last power-off failed):
      # never let one job see another's results.
      find ${results} -mindepth 1 -delete

      # A fresh scratch disk: microvm.nix creates an empty one when missing.
      rm -f ${scratch}

      install -d -m 0700 /run/multimeter
      date +%s > /run/multimeter/vm-booted
    '';
  };

  # After every power-off (as root): hand the job's results to the publisher.
  # They are moved as they are; the publisher validates them (types, sizes,
  # no links) before anything is published.
  afterPowerOff = pkgs.writeShellApplication {
    name = "multimeter-vm-after-power-off";
    runtimeInputs = [ pkgs.coreutils pkgs.findutils ];
    text = ''
      spool=${cfg.internal.publisherSpool}
      if [ -z "$(find ${results} -mindepth 1 -maxdepth 1 -print -quit)" ]; then
        exit 0
      fi

      entry="$spool/$(date -u +%Y%m%dT%H%M%S%NZ)"
      install -d -m 0700 "$entry" "$entry/files"
      find ${results} -mindepth 1 -maxdepth 1 -exec mv -t "$entry/files" -- {} +
      printf '{"booted":%s,"stopped":%s}\n' \
        "$(cat /run/multimeter/vm-booted 2>/dev/null || echo null)" "$(date +%s)" \
        > "$entry/vm.json"
      chown -R --no-dereference multimeter-publisher:multimeter-publisher "$entry"

      # Bounded if the publisher falls behind: keep the newest entries.
      find "$spool" -mindepth 1 -maxdepth 1 -type d -printf '%f\n' | sort | head -n -${toString cfg.vm.spoolEntries} \
        | while read -r old; do rm -rf -- "''${spool:?}/$old"; done
    '';
  };
in {
  imports = [ inputs.microvm.nixosModules.host ];

  options.multimeter.internal.vmAgentName = mkOption {
    type     = types.str;
    readOnly = true;
    internal = true;
    default  = "${config.networking.hostName}-bench-vm";
  };

  options.multimeter.vm = {
    enable = lib.mkEnableOption "the bench microVM (moves the agent off the host)";

    idle = mkOption {
      type        = types.enum [ "poll" "poll-in-jobs" "haltpoll" "halt" ];
      default     = "poll-in-jobs";
      description = ''
        What an idle guest vCPU does. Halting exits to the (nested)
        hypervisor, and waking from there is slow and jittery.

        Measured on the DigitalOcean droplet (A/A, Automerge fast tier, 10
        rounds of ~50 benchmarks):

        - `poll-in-jobs` (default): boot with the haltpoll driver and the
          menu governor (which, unlike haltpoll's, honours disabled
          states); while a job that measures runs (its pipeline sets
          `MULTIMETER_MEASURE: "1"`), its steps disable every idle state but
          polling (the step shell), and the next job's fresh VM starts able
          to sleep. Other jobs let the vCPUs sleep. Median |change| ~1.15%, ~5.5 false positives per round,
          ~161 s per round; CPU busy only during jobs.
        - `poll` (`idle=poll`): spin, never halt. ~1.3%, ~5.5, ~172 s; the
          VM keeps every CPU of the droplet at 100%, even between jobs.
        - `haltpoll` (cpuidle-haltpoll): spin briefly (adaptive, ~200 µs),
          then halt. 2.8–4.8%, 15–22, ~130 s.
        - `halt`: halt at once. ~3.7%, ~18.
      '';
    };

    pollHousekeeping = mkOption {
      type        = types.bool;
      default     = true;
      description = ''
        With `idle = "poll-in-jobs"`: also poll on the housekeeping vCPUs.
        They are pinned to the host's housekeeping cores, where Woodpecker,
        Caddy and the publisher run; `false` leaves those cores to the host
        during jobs. Measured once (smoke #39): 6 of 10 rounds as quiet as
        `true`, but 4 consecutive rounds ~15% apart; unresolved.
      '';
    };

    egressAllow = mkOption {
      type        = types.listOf types.str;
      default     = [
        "codeload.github.com"
        "crates.io"
        "github.com"
        "index.crates.io"
        "objects.githubusercontent.com"
        "registry.npmjs.org"
        "static.crates.io"
      ];
      description = ''
        Host names the VM may reach (HTTPS only, via the host's proxy).
        Everything else is refused and logged by tinyproxy.
      '';
    };

    scratchMiB = mkOption {
      type        = types.ints.positive;
      default     = 30 * 1024;
      description = ''
        The job's scratch disk, the guest's /var/lib/multimeter-work:
        workspaces, and the overlay that pull requests build into. A sparse
        file on the host's work partition, recreated empty before every
        boot (so space is used only while a job writes).
      '';
    };

    resultsMiB = mkOption {
      type        = types.ints.positive;
      default     = 256;
      description = ''
        Size of the job's results directory (`$MULTIMETER_RESULTS`): a host
        tmpfs, so it costs host RAM only while full, and a job can't fill
        the disk. Holds comparison reports, graphs and logs, not builds.
      '';
    };

    spoolEntries = mkOption {
      type        = types.ints.positive;
      default     = 20;
      description = "Uncollected results kept for the publisher; older ones are dropped.";
    };

    memoryMiB = mkOption {
      type        = types.ints.positive;
      default     = 5120;
      description = ''
        Guest memory, backed by 2 MiB hugepages reserved at boot (so the host
        loses this much RAM even while the VM is down). Leave the host ~2.5 GB.
      '';
    };
  };

  config = lib.mkMerge [
    # The host module is imported unconditionally; keep it inert when off.
    { microvm.host.enable = lib.mkDefault cfg.vm.enable; }

    (lib.mkIf cfg.vm.enable {
      assertions = [{
        assertion = cpus == lib.range 0 (lib.length cpus - 1);
        message   = "multimeter.vm: housekeeping + bench cores must be 0..n-1 (vCPU i is pinned to CPU i).";
      }];

      boot.kernelParams = [ "hugepagesz=2M" "hugepages=${toString (cfg.vm.memoryMiB / 2)}" ];

      # Host end of the tap. No NAT and no forwarding: the guest's only way
      # out is the proxy below.
      systemd.network.networks."30-${tap}" = {
        matchConfig.Name = tap;
        address          = [ "${hostIp}/30" ];
        networkConfig.ConfigureWithoutCarrier = true;
        linkConfig.RequiredForOnline = "no";
      };

      # From the guest: Woodpecker's gRPC port and the proxy; nothing else.
      networking.firewall.interfaces.${tap}.allowedTCPPorts = [ cfg.internal.grpcPort proxyPort ];

      # Egress allowlist. HTTPS (CONNECT to 443) to the listed hosts only;
      # refusals are logged to the journal (`journalctl -u tinyproxy`).
      services.tinyproxy = {
        enable   = true;
        settings = {
          Listen            = null; # all addresses; the firewall limits it to the tap
          Port              = proxyPort;
          Allow             = [ guestIp ];
          ConnectPort       = [ 443 ];
          Filter            = egressFilter;
          FilterDefaultDeny = true;
          FilterType        = "ere";
          FilterURLs        = false;
          LogLevel          = "Info";
          Timeout           = 600;
        };
      };

      fileSystems.${results} = {
        device  = "tmpfs";
        fsType  = "tmpfs";
        options = [
          "size=${toString cfg.vm.resultsMiB}M" "mode=0700"
          "uid=${toString runnerUid}" "gid=${toString runnerUid}"
          "nodev" "noexec" "nosuid"
        ];
      };

      systemd.tmpfiles.rules = [
        "d ${dirOf scratch} 0700 microvm kvm -"
        "d ${lanes} 0700 ${toString runnerUid} ${toString runnerUid} -"
        "d ${dirOf cfg.internal.agentToken} 0700 root root -"
        "r ${dirOf cfg.internal.agentToken}/secret" # the old shared secret
      ];

      microvm.vms.bench = {
        inherit pkgs;

        # A deploy must not kill the job running in the VM. The VM reboots
        # after every job from the newly deployed image (`current`), so
        # updates arrive with the next job anyway.
        restartIfChanged = false;
        specialArgs.bench = {
          inherit affinity guestIp hostIp lanes mac results scratch tap runnerUid;
          scratchMiB = cfg.vm.scratchMiB;
          proxy     = "http://${hostIp}:${toString proxyPort}";
          agentName = cfg.internal.vmAgentName;
          inherit (cfg) cpu;
          memoryMiB = cfg.vm.memoryMiB;
          idle      = cfg.vm.idle;
          # vCPUs that poll during measuring jobs (vCPU i = host CPU i).
          pollCpus  = if cfg.vm.pollHousekeeping then cfg.internal.allCpus else cfg.cpu.bench;
          secretDir = dirOf cfg.internal.agentToken;
          server    = "${hostIp}:${toString cfg.internal.grpcPort}";
          vcpu      = lib.length cpus;
        };
        config.imports = [ ../vm/bench.nix ];
      };

      # vCPU threads need the bench cores, so the VM lives in the one slice
      # allowed them. Its other threads keep the housekeeping affinity.
      systemd.services."microvm@bench".serviceConfig = {
        Slice = "multimeter.slice";

        # `+`: as root. A failed collection (`-`) must not stop the next
        # job; the next boot empties the directory anyway.
        ExecStartPre = [ "+${lib.getExe beforeBoot}" ];
        ExecStopPost = [ "-+${lib.getExe afterPowerOff}" ];

        # microvm.nix's shutdown presses the power button and waits for
        # $MAINPID. After a job the guest has already powered itself off, so
        # there is no MAINPID and `waitpid` fails; only shut down a VM that
        # is still running.
        ExecStop = [
          ""
          # `$$`: a literal `$` for the shell (systemd expands `$VAR` itself).
          "${pkgs.runtimeShell} -c '[ -z \"$$MAINPID\" ] || exec /var/lib/microvms/%i/booted/bin/microvm-shutdown'"
        ];
      };

      # Boot a deployed image without cutting a job short (`deploy` starts
      # this). After a job the next VM boots `current` anyway, so only an
      # idle VM needs restarting: hold the queue, check again, restart.
      systemd.services.multimeter-vm-refresh = {
        description = "Restart the bench VM on the deployed image, if no job runs";
        path = [ pkgs.curl pkgs.jq pkgs.systemd ];
        serviceConfig = {
          Type = "oneshot";
          LoadCredential = [ "woodpecker-token:${config.sops.secrets."woodpecker/api-token".path}" ];
        };
        script = let
          api = "http://127.0.0.1:${toString cfg.internal.woodpeckerPort}/api/queue";
        in ''
          set -euo pipefail
          token="$(cat "$CREDENTIALS_DIRECTORY/woodpecker-token")"
          queue() { curl -sf -H "Authorization: Bearer $token" "$@"; }
          running() { queue ${api}/info | jq -e '.stats.running_count'; }

          if [ "$(running)" -gt 0 ]; then
            echo "a job is running; the VM after it boots the deployed image"
            exit 0
          fi
          queue -X POST ${api}/pause
          trap 'queue -X POST ${api}/resume' EXIT
          if [ "$(running)" -gt 0 ]; then
            echo "a job started; the VM after it boots the deployed image"
            exit 0
          fi
          systemctl restart microvm@bench.service
          echo "bench VM restarted on the deployed image"
        '';
      };
    })
  ];
}
