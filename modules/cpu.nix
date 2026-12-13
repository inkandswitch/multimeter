# Clean-run settings for the host: keep the bench cores quiet.
#
#   ┌── housekeeping ──────────────┐┌── bench ────────────────────────┐
#   │ IRQs, kernel workqueues      ││ only the current job:           │
#   │ system.slice, user.slice     ││ its build (all cores), then the │
#   │ (Woodpecker server, Caddy,   ││ measured binary (taskset here)  │
#   │ sshd, nix-daemon, …)         ││ later: the microVM's vCPUs      │
#   └──────────────────────────────┘└─────────────────────────────────┘
#     multimeter.slice (the agent's jobs, later the VM) may use both
#
# The agent process itself stays on housekeeping; a job step moves onto the
# bench cores only through `multimeter-build` / `multimeter-bench`.
#
# Why cgroups and not `isolcpus`: `isolcpus` takes the bench cores out of load
# balancing, so a build allowed to run on every core still piles onto the one
# it started on. On a 4-vCPU host that means compiling on a single core.
# Fencing everything else onto the housekeeping cores with systemd's
# `AllowedCPUs` keeps the bench cores just as empty, but a job's build can
# spread across all of them before the measured binary is pinned with
# `taskset`. Only one job runs at a time, so nothing else competes.
{ config, lib, ... }:
let
  inherit (config.multimeter.cpu) bench housekeeping;
  all = "${housekeeping},${bench}";

  # Narrow a built-in slice without replacing its upstream unit file.
  confine = cpus: {
    overrideStrategy = "asDropin";
    sliceConfig.AllowedCPUs = cpus;
  };

  # Kernel / taskset CPU list, e.g. "1-3" or "0,2,4-6".
  cpuList = lib.types.strMatching "[0-9]+(-[0-9]+)?(,[0-9]+(-[0-9]+)?)*";
in {
  # Declared here, not in options.nix, so the bench microVM (vm/bench.nix)
  # can import this module on its own and use the same split.
  options.multimeter.cpu = {
    housekeeping = lib.mkOption {
      type        = cpuList;
      example     = "0";
      description = "Cores for the OS, Woodpecker, the publisher and the agent itself.";
    };

    bench = lib.mkOption {
      type        = cpuList;
      example     = "1-3";
      description = ''
        Cores kept for benchmarks: fenced off from every other service, with
        `nohz_full` and `rcu_nocbs`. Builds may use them; measurements own them.
      '';
    };
  };

  options.multimeter.internal.allCpus = lib.mkOption {
    type     = lib.types.str;
    readOnly = true;
    internal = true;
    default  = all;
  };

  config = {
    boot.kernelParams = [
      "irqaffinity=${housekeeping}"
      "workqueue.unbound_cpus=${housekeeping}"
      # Fewer timer ticks and RCU callbacks on the bench cores while a single
      # benchmark thread runs on each.
      "nohz_full=${bench}"
      "rcu_nocbs=${bench}"
    ];

    # Default affinity for PID 1 and everything it starts (the agent too),
    # plus cgroup fences for everything that is not the benchmark job.
    systemd.settings.Manager.CPUAffinity = housekeeping;

    systemd.slices = {
      system = confine housekeeping;
      user   = confine housekeeping;
      ssh.sliceConfig.AllowedCPUs = housekeeping; # top-level, from common.nix

      multimeter = {
        description = "Benchmark jobs (may use the bench cores)";
        sliceConfig.AllowedCPUs = all;
      };
    };

    # No-op on VMs without cpufreq; takes effect on bare metal.
    powerManagement.cpuFreqGovernor = lib.mkDefault "performance";

    # Nothing that wakes on its own schedule during a run. GC, store
    # optimisation and fstrim run from maintenance.nix, only when idle.
    services.fstrim.enable    = false;
    services.logrotate.enable = false; # everything logs to the journal
    system.autoUpgrade.enable = false;

    # Uncapped, the journal reached 3.9 GB on the subduction staging droplet.
    services.journald.settings.Journal = {
      RuntimeMaxUse = "256M";
      SystemMaxUse  = "1G";
    };
  };
}
