# Toolchains and benchmark commands on the agent's PATH.
#
# A pipeline can use whatever is on the agent's PATH, on the host or in the
# microVM (both import this module). Pinning it here keeps runs reproducible.
{ lib, pkgs, ... }:
let
  # Automerge pins 1.90 in rust/rust-toolchain.toml; match it so numbers are
  # comparable with Autometer's.
  rustAutomerge = pkgs.rust-bin.stable."1.90.0".minimal;

  noiseAutomerge = pkgs.writeShellApplication {
    name = "multimeter-noise-automerge";
    runtimeInputs = with pkgs; [ coreutils gawk git gnused jq rustAutomerge stdenv.cc util-linux ];
    text = builtins.readFile ../pipelines/automerge-noise.sh;
  };
  benchAutomerge = pkgs.writeShellApplication {
    name = "multimeter-bench-automerge";
    runtimeInputs = with pkgs; [ coreutils git gnugrep jq rustAutomerge stdenv.cc util-linux ];
    text = builtins.readFile ../pipelines/automerge-bench.sh;
  };
  isolationCheck = pkgs.writeShellApplication {
    name = "multimeter-isolation-check";
    runtimeInputs = with pkgs; [ coreutils curl getent git gnugrep gnused ];
    text = builtins.readFile ../pipelines/isolation-check.sh;
  };
in {
  options.multimeter.toolchains = lib.mkOption {
    type        = lib.types.listOf lib.types.package;
    default     = [ ];
    description = "Packages added to the benchmark agent's PATH.";
  };

  # `pkgs.rust-bin` comes from rust-overlay, applied in common.nix (the VM
  # reuses the host's pkgs).
  config = {
    multimeter.toolchains = with pkgs; [
      benchAutomerge
      curl
      isolationCheck
      jq
      noiseAutomerge
      pkg-config
      rustAutomerge
      stdenv.cc
    ];
  };
}
