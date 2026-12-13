# multimeter: the benchmark machine.
#
# DigitalOcean CPU-Optimized, Regular Intel, 4 vCPU / 8 GB / 100 GB
# (slug `c2-4vcpu-8gb`, IPv4 + IPv6).
# To resize (e.g. to 8 vCPU / 16 GB, "CPU and RAM only"), update the CPU
# split below and `deploy`.
#
#   4 vCPU: housekeeping 0,   bench 1-3
#   8 vCPU: housekeeping 0-1, bench 2-7
#
# Before installing, confirm nested KVM on the actual droplet:
#
#   ls -l /dev/kvm; grep -m1 -o -E 'vmx|svm' /proc/cpuinfo; cat /sys/module/kvm_*/parameters/nested
{ ... }:
{
  # Repos multimeter runs pipelines for (their own .woodpecker/, checked by
  # the config extension).
  imports = [
    ../repos/automerge.nix
    ../repos/multimeter-smoke.nix
    ../repos/multimeter.nix
  ];

  multimeter = {
    publicHostname = "multimeter.inkandswitch.com";
    deployHost     = "multimeter.inkandswitch.com";

    cpu = {
      housekeeping = "0";
      bench        = "1-3";
    };

    # Run the agent in the bench microVM (modules/vm.nix). Takes 5 GiB of
    # hugepages at boot: reboot once after enabling.
    vm.enable = true;
    # Being measured: poll only on the bench vCPUs during measuring jobs.
    vm.pollHousekeeping = false;

    # 100 GB disk: 60 GB for job workspaces and caches, ~40 GB for / and the
    # Nix store. Fixed at install.
    workDiskSize = "60G";

    github.oauthClientId = "Ov23lizrHLXQFkgyiTZx";

    # Dashboard: members of inkandswitch (once the org approves the OAuth
    # app), plus these logins.
    dashboard = {
      githubOrg   = "inkandswitch";
      githubUsers = [ "expede" ];
    };

    # Comments on PRs as github.com/apps/inkandswitch-multimeter; graphs and
    # reports go to Spaces. Keys are in sops.
    publisher = {
      githubAppId = 6184620;
      discord     = true;
      spaces = {
        bucket = "multimeter-artifacts";
        region = "sfo3";
      };
    };

    woodpecker = {
      admins = [ "expede" ];
      orgs   = [ "automerge" "inkandswitch" ];
    };

    stateVersion = "26.11";
  };
}
