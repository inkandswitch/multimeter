# Nix daemon settings.
#
# No automatic GC or store optimisation: both run from the `maintenance` job
# (see maintenance.nix), which holds the machine lock exclusively, so they
# never land in the middle of a benchmark.
{ pkgs, ... }:
{
  nix = {
    package = pkgs.nixVersions.stable;

    gc.automatic       = false;
    optimise.automatic = false;

    settings = {
      download-buffer-size  = 268435456; # 256 MiB
      experimental-features = [ "flakes" "nix-command" ];
      trusted-substituters  = [ "https://cache.nixos.org" ];
      trusted-users         = [ "root" "@wheel" ];
    };
  };
}
