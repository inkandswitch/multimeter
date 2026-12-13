# The benchmark agent: Woodpecker's local backend, one workflow at a time.
#
# Used in two places: directly on the host (`multimeter.vm` off) and inside
# the bench microVM (`vm/bench.nix`). Same definition, so a
# job sees the same tools, paths and pinning helpers in both.
#
# With `isolateSteps` (the VM), the agent runs as root and every step goes
# through the `multimeter` step shell, which drops to the unprivileged
# `runner` user: job code can't read the agent's secret or touch the agent,
# and only trusted runs may write the build caches. See
# ../nix/multimeter-step-shell.sh.
{ config, lib, pkgs, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.multimeter;
  agent = cfg.agent;

  workRoot  = "/var/lib/multimeter-work";
  agentHome = "${workRoot}/agent";
  lanesStore = "/var/lib/multimeter/lanes";

  user = if agent.isolateSteps then "root" else "woodpecker-agent";

  # Steps start on the housekeeping cores (the agent's affinity). These move a
  # command onto every core (to build) or onto the bench cores (to measure).
  # `taskset` can widen affinity because the agent's cgroup allows all cores.
  pin = name: cpus: description: pkgs.writeShellApplication {
    inherit name;
    runtimeInputs = [ pkgs.util-linux ];
    text = ''
      # ${description}
      exec taskset --cpu-list ${cpus} "$@"
    '';
  };

  # `image: multimeter` in a step names this shell. Not writeShellApplication:
  # bash must start with `-p` (see the script), which only the shebang can
  # do before the environment is read. Our tools come first on PATH.
  stepShell = pkgs.writeTextFile {
    name        = "multimeter";
    executable  = true;
    destination = "/bin/multimeter";
    text = ''
      #!${pkgs.bash}/bin/bash -p
      set -o errexit -o nounset -o pipefail
      export PATH="${lib.makeBinPath [ pkgs.bash pkgs.coreutils pkgs.util-linux ]}:$PATH"
    '' + builtins.readFile ../nix/multimeter-step-shell.sh;
    checkPhase = "${lib.getExe pkgs.shellcheck} -s bash $target";
  };

  tools = pkgs.symlinkJoin {
    name  = "multimeter-step-tools";
    paths = [
      stepShell
      (pin "multimeter-build" cfg.internal.allCpus "Run a command on every core (compile).")
      (pin "multimeter-bench" cfg.cpu.bench "Run a command on the bench cores only (measure).")
    ];
  };

  # With `oneJob` the agent exits (and the VM powers off) as soon as the job
  # is done. Upstream sends logs in batches once a second and drops whatever
  # is queued at exit, so a short step could lose all its output. The patch
  # sends the queue before exiting.
  package = if agent.oneJob
    then pkgs.woodpecker-agent.overrideAttrs (old: {
      patches = (old.patches or [ ]) ++ [ ../nix/woodpecker-agent-flush-logs.patch ];
    })
    else pkgs.woodpecker-agent;

  proxyEnv = lib.optionalAttrs (agent.proxy != null) {
    HTTP_PROXY  = agent.proxy;
    HTTPS_PROXY = agent.proxy;
    http_proxy  = agent.proxy;
    https_proxy = agent.proxy;
    # gRPC to the Woodpecker server must not go through the proxy.
    NO_PROXY    = agent.noProxy;
    no_proxy    = agent.noProxy;
  };
in {
  options.multimeter.agent = {
    enable = lib.mkEnableOption "the Woodpecker benchmark agent";

    server = mkOption {
      type        = types.str;
      example     = "127.0.0.1:9000";
      description = "Woodpecker server gRPC address.";
    };

    name = mkOption {
      type        = types.str;
      example     = "multimeter-bench-vm";
      description = "Name shown in Woodpecker's agent list (`<machine>-<lane>-<host|vm>`).";
    };

    secretFile = mkOption {
      type        = types.str;
      description = "File holding the agent's token. Read by systemd (as root) and handed over as a credential.";
    };

    oneJob = mkOption {
      type        = types.bool;
      default     = false;
      description = ''
        Exit after one workflow and power the machine off. Inside the microVM
        this gives every job a fresh VM: `microvm@` restarts it.
      '';
    };

    isolateSteps = mkOption {
      type        = types.bool;
      default     = false;
      description = ''
        Run the agent as root and every step as the unprivileged `runner`
        user, with trust-aware access to the build caches at
        ${lanesStore}. For the microVM, where root is still inside the VM.
      '';
    };

    runnerUid = mkOption {
      type        = types.int;
      default     = 2000;
      description = "uid/gid of `runner`, which owns the build caches on the host's share.";
    };

    results = mkOption {
      type        = types.nullOr types.str;
      default     = null;
      description = "Directory for the job's results, exported to steps as `MULTIMETER_RESULTS` (the publisher reads it).";
    };

    proxy = mkOption {
      type        = types.nullOr types.str;
      default     = null;
      example     = "http://10.42.0.1:3128";
      description = "HTTP(S) proxy for the agent, clones and steps (the only way out of the VM).";
    };

    noProxy = mkOption {
      type        = types.str;
      default     = "localhost,127.0.0.1";
      description = "Hosts reached directly, bypassing `proxy` (the Woodpecker server).";
    };
  };

  config = lib.mkIf agent.enable (lib.mkMerge [
    {
      services.woodpecker-agents.agents.bench = {
        enable = true;
        inherit package;

        environment = {
          WOODPECKER_SERVER            = agent.server;
          WOODPECKER_AGENT_SECRET_FILE = "%d/agent-secret";
          WOODPECKER_AGENT_CONFIG_FILE = "${agentHome}/agent.conf";
          WOODPECKER_HOSTNAME          = agent.name;
          WOODPECKER_AGENT_LABELS      = "lane=bench";
          WOODPECKER_HEALTHCHECK       = "false";

          # One benchmark at a time on the whole machine.
          WOODPECKER_MAX_WORKFLOWS         = "1";
          WOODPECKER_AGENT_SINGLE_WORKFLOW = lib.boolToString agent.oneJob;

          WOODPECKER_BACKEND                = "local";
          WOODPECKER_BACKEND_LOCAL_TEMP_DIR = "${agentHome}/tmp";
        } // proxyEnv // lib.optionalAttrs (agent.results != null) {
          MULTIMETER_RESULTS = agent.results;
        };

        # A step's `image:` names its shell, looked up on this PATH. Steps use
        # `multimeter`; plain `bash` is deliberately absent so it can't be
        # picked to bypass the step shell. `plugin-git` must be here, or the
        # agent downloads one per run.
        path = (with pkgs; [
          coreutils
          findutils
          git
          git-lfs # the clone step always runs `git lfs fetch`
          gnugrep
          gnused
          tools
          util-linux # taskset, lscpu
          woodpecker-plugin-git
        ]) ++ cfg.toolchains;
      };

      systemd.services.woodpecker-agent-bench = {
        unitConfig = {
          RequiresMountsFor = [ workRoot ];
        } // lib.optionalAttrs agent.oneJob {
          # Done (or broken): power off; the host boots a fresh VM.
          SuccessAction = "poweroff";
          FailureAction = "poweroff";
        };

        serviceConfig = {
          # The only unit whose cgroup allows the bench cores (see cpu.nix).
          # The agent itself keeps the default housekeeping affinity, so its
          # own (Go runtime) threads never wake on a bench core. Job steps
          # widen their affinity with `multimeter-build` / `multimeter-bench`.
          Slice = "multimeter.slice";

          DynamicUser = lib.mkForce false;
          User        = user;
          Group       = user;

          LoadCredential = [ "agent-secret:${agent.secretFile}" ];
          ReadWritePaths = [ agentHome ];

          # Local-backend steps inherit the unit's sandbox. JITs (Node's V8)
          # need writable+executable memory, and Automerge has JS benchmarks.
          MemoryDenyWriteExecute = lib.mkForce false;

          # Benchmarks may turn off address-space randomisation for their own
          # process (`setarch -R`), which is a personality(2) change.
          LockPersonality = lib.mkForce false;
        } // lib.optionalAttrs agent.oneJob {
          Restart = lib.mkForce "no";
        };
      };

      environment.etc."multimeter/bench-cpus".text = cfg.cpu.bench;
      environment.etc."multimeter/all-cpus".text   = cfg.internal.allCpus;
    }

    (lib.mkIf (!agent.isolateSteps) {
      users.groups.woodpecker-agent = { };
      users.users.woodpecker-agent = {
        isSystemUser = true;
        group        = "woodpecker-agent";
        home         = agentHome;
      };

      systemd.tmpfiles.rules = [
        "d ${agentHome}     0700 woodpecker-agent woodpecker-agent -"
        "d ${agentHome}/tmp 0700 woodpecker-agent woodpecker-agent -"
      ];
    })

    (lib.mkIf agent.isolateSteps {
      users.groups.runner.gid = agent.runnerUid;
      users.users.runner = {
        isSystemUser = true;
        group        = "runner";
        uid          = agent.runnerUid;
        home         = "/var/empty";
      };

      # Root-owned but traversable, so `runner` reaches its own job directory
      # (the step shell hands it over) and nothing else. The cache store's
      # parent stays root-only: steps see the caches only as the step shell
      # mounts them.
      systemd.tmpfiles.rules = [
        "d ${agentHome}          0711 root root -"
        "d ${agentHome}/tmp      0711 root root -"
        "d /var/lib/multimeter   0700 root root -"
      ];

      # Root inside the VM is the point: the VM is the security boundary.
      # The step shell needs mounts, chown and setuid to set up each step and
      # drop to `runner`, so relax the parts of nixpkgs' sandbox that forbid
      # them (user namespace, capability bounding set, syscall filter).
      systemd.services.woodpecker-agent-bench.serviceConfig = {
        PrivateUsers           = lib.mkForce false;
        CapabilityBoundingSet  = lib.mkForce [
          "CAP_CHOWN" "CAP_DAC_OVERRIDE" "CAP_FOWNER" "CAP_KILL"
          "CAP_SETGID" "CAP_SETPCAP" "CAP_SETUID" "CAP_SYS_ADMIN"
        ];
        SystemCallFilter       = lib.mkForce [ ];
        ReadWritePaths         = [ lanesStore ];

        # The step shell switches idle vCPUs to polling for the job
        # (multimeter.vm.idle = "poll-in-jobs"): a write to /sys.
        ProtectKernelTunables  = lib.mkForce false;

        # systemd installs this unit's seccomp filters late and, to do so,
        # drops CAP_SETUID from the process unless it is ambient
        # (src/core/exec-invoke.c, keep_seccomp_privileges). The step shell
        # needs it to switch to `runner`; the switch then clears it, ambient
        # included, and no-new-privs keeps it gone.
        AmbientCapabilities    = [ "CAP_SETUID" ];
      };
    })
  ]);
}
