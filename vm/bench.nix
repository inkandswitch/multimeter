# The bench microVM guest: just the Woodpecker agent and its toolchains.
#
# Built from the host's pkgs and the same agent/cpu/toolchain modules, so a
# job sees the same tools, paths and pinning helpers as on the host. `bench`
# (specialArgs from ../modules/vm.nix) carries the host's choices.
{ bench, lib, ... }:
{
  imports = [
    ../modules/agent.nix
    ../modules/cpu.nix
    ../modules/toolchains.nix
  ];

  networking.hostName  = "bench";

  # Nobody logs in to the guest (no passwords, no SSH): no login prompts on
  # its consoles, which are forwarded to the host's journal.
  systemd.services."serial-getty@ttyS0".enable = false;
  systemd.services."serial-getty@hvc0".enable  = false;
  systemd.services."getty@tty1".enable         = false;

  # See multimeter.vm.idle. `force`: load even if the hypervisor doesn't
  # advertise KVM's poll-control feature. poll-in-jobs needs the menu
  # governor: the haltpoll governor ignores disabled idle states.
  boot.kernelParams = {
    poll           = [ "idle=poll" ];
    poll-in-jobs   = [ "cpuidle_haltpoll.force=1" "cpuidle.governor=menu" ];
    haltpoll       = [ "cpuidle_haltpoll.force=1" ];
    halt           = [ ];
  }.${bench.idle};
  boot.kernelModules = lib.optional (lib.elem bench.idle [ "haltpoll" "poll-in-jobs" ]) "cpuidle-haltpoll";
  # Read by the step shell: the vCPUs that poll during measuring jobs.
  environment.etc."multimeter/poll-in-jobs" = lib.mkIf (bench.idle == "poll-in-jobs") { text = bench.pollCpus; };
  system.stateVersion  = "26.11";

  microvm = {
    hypervisor  = "cloud-hypervisor";
    vcpu        = bench.vcpu;
    mem         = bench.memoryMiB;
    hugepageMem = true;

    # Lets cloud-hypervisor tell systemd when the guest is up (sd_notify).
    vsock.cid = 3;

    # Merged into microvm.nix's own `--cpus boot=N`.
    cloud-hypervisor.extraArgs = [ "--cpus" bench.affinity ];

    interfaces = [{
      type = "tap";
      id   = bench.tap;
      mac  = bench.mac;
    }];

    # Workspaces and pull requests' overlays: on disk, not in the guest's RAM
    # (tmpfs root). Empty every boot (the host deletes it; microvm.nix
    # recreates it).
    volumes = [{
      image      = bench.scratch;
      mountPoint = "/var/lib/multimeter-work";
      size       = bench.scratchMiB;
      fsType     = "ext4";
      label      = "scratch";
    }];

    # No /nix/store share: the guest boots from its own read-only erofs image
    # (microvm.storeOnDisk), so it sees only its closure, not the host's store.
    shares = [
      {
        # Only the agent token; nothing else from /var/lib/multimeter.
        proto      = "virtiofs";
        tag        = "agent-token";
        source     = bench.secretDir;
        mountPoint = bench.secretDir;
        readOnly   = true;
      }
      {
        # Build caches and results, kept across VM restarts. Mounted under
        # root-only /var/lib/multimeter; steps see it only as the step shell
        # mounts it (read-write for trusted runs, an overlay otherwise).
        proto      = "virtiofs";
        tag        = "lanes";
        source     = bench.lanes;
        mountPoint = "/var/lib/multimeter/lanes";
      }
      {
        # This job's results, collected by the host when the VM powers off.
        # Every run may write here, trusted or not: the publisher treats it
        # all as hostile.
        proto      = "virtiofs";
        tag        = "results";
        source     = bench.results;
        mountPoint = "/var/lib/multimeter-work/agent/results";
      }
    ];
  };

  networking = {
    useDHCP     = false;
    useNetworkd = true;
    firewall.enable = true; # nothing listens; outbound only
  };

  # Only the /30 to the host: no default route and no DNS. Everything
  # outside goes through the host's allowlist proxy, which resolves names.
  systemd.network.networks."10-bench" = {
    matchConfig.MACAddress = bench.mac;
    address = [ "${bench.guestIp}/30" ];
  };
  networking.nameservers = lib.mkForce [ ];

  multimeter = {
    inherit (bench) cpu;

    agent = {
      enable     = true;
      name       = bench.agentName;
      server     = bench.server;
      secretFile = "${bench.secretDir}/token";
      results    = "/var/lib/multimeter-work/agent/results";
      oneJob     = true;

      isolateSteps = true;
      runnerUid    = bench.runnerUid;
      proxy        = bench.proxy;
      noProxy      = "${bench.hostIp},localhost,127.0.0.1";
    };
  };

  # Everything the guest logs goes to its console, which the host's journal
  # records: `journalctl -u microvm@bench` shows the agent and step shell.
  services.journald.settings.Journal = {
    ForwardToConsole = true;
    MaxLevelConsole  = "info";
  };

  # No logins: the VM is disposable. Debug from the host as above.
  users.mutableUsers         = false;
  users.allowNoPasswordLogin = true;
}
