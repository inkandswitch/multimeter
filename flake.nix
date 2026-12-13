{
  description = "multimeter: self-hosted benchmark machine (Woodpecker on NixOS, DigitalOcean)";

  inputs = {
    command-utils.url = "git+https://tangled.org/expede.wtf/nix-command-utils";

    disko.url = "github:nix-community/disko";
    disko.inputs.nixpkgs.follows = "nixpkgs";

    flake-utils.url = "github:numtide/flake-utils";

    home-manager.url = "github:nix-community/home-manager/release-26.11";
    home-manager.inputs.nixpkgs.follows = "nixpkgs";

    # The bench microVM (cloud-hypervisor), from milestone 3.
    microvm.url = "github:microvm-nix/microvm.nix";
    microvm.inputs.nixpkgs.follows = "nixpkgs";

    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";

    # Pinned Rust toolchains for benchmarks (repos pin their own versions).
    rust-overlay.url = "github:oxalica/rust-overlay";
    rust-overlay.inputs.nixpkgs.follows = "nixpkgs";

    sops-nix.url = "github:Mic92/sops-nix";
    sops-nix.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs = {
    self,
    command-utils,
    disko,
    flake-utils,
    home-manager,
    microvm,
    nixpkgs,
    rust-overlay,
    sops-nix,
    ...
  }: let
    targetSystem = "x86_64-linux";

    # One entry per machine. The attribute name is the NixOS hostname and the
    # flake attribute (`nixos-rebuild --flake .#<name>`).
    hosts = {
      multimeter = ./hosts/multimeter.nix;
    };

    mkHost = hostname: module:
      nixpkgs.lib.nixosSystem {
        system = targetSystem;

        specialArgs = {
          inherit hostname;
          inputs = { inherit command-utils microvm rust-overlay; };
        };

        modules = [
          disko.nixosModules.disko
          home-manager.nixosModules.home-manager
          sops-nix.nixosModules.sops

          ./modules/common.nix
          module
        ];
      };
  in {
    nixosConfigurations = nixpkgs.lib.mapAttrs mkHost hosts;

    # `nix flake check` builds every host's system closure.
    checks.${targetSystem} = nixpkgs.lib.mapAttrs
      (_: host: host.config.system.build.toplevel)
      self.nixosConfigurations;
  } //
  flake-utils.lib.eachDefaultSystem (system: let
    pkgs = import nixpkgs { inherit system; };
    cmd  = command-utils.cmd.${system};

    command_menu = command-utils.commands.${system} [
      {
        commands = import ./nix/commands.nix {
          inherit pkgs cmd;
          deployHosts = nixpkgs.lib.mapAttrs
            (_: host: host.config.multimeter.deployHost)
            self.nixosConfigurations;
        };
        packages = [ ];
      }
    ];
  in {
    devShells.default = pkgs.mkShell {
      name = "multimeter-shell";

      # `command_menu` is a list of packages.
      nativeBuildInputs = command_menu ++ [
        pkgs.age
        pkgs.git
        pkgs.jq
        pkgs.nixos-rebuild
        pkgs.openssh
        pkgs.sops
      ];

      shellHook = ''
        export MULTIMETER_ROOT="$(pwd)"
        menu
      '';
    };

    formatter = pkgs.nixpkgs-fmt;
  });
}
