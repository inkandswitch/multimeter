# Base system: accounts, post-quantum SSH, Caddy, firewall. Mostly bedrock's
# `modules/common.nix`, minus the Subduction and observability stack.
#
# Differences from bedrock:
#
# - No Tailscale. WireGuard's key exchange is plain X25519, which the
#   Dec 2026 NSA PQC advisory implicates. Admin access is SSH (ML-KEM hybrid).
# - Caddy serves Woodpecker's webhook directly and everything else through
#   oauth2-proxy (see dashboard.nix), so the dashboard is team-only.
# - No zram: page compression costs CPU at moments we don't control.
{ config, inputs, lib, pkgs, hostname, ... }:
let
  cfg = config.multimeter;
in {
  imports = [
    ./accounts.nix
    ./agent.nix
    ./cpu.nix
    ./dashboard.nix
    ./digitalocean.nix
    ./disk-config.nix
    ./hardware-configuration.nix
    ./maintenance.nix
    ./nix.nix
    ./options.nix
    ./pipelines.nix
    ./publisher.nix
    ./secrets.nix
    ./toolchains.nix
    ./vm.nix
    ./woodpecker.nix
  ];

  # rust-overlay for pinned Rust toolchains (toolchains.nix); the bench
  # microVM reuses these pkgs.
  nixpkgs.overlays = [ inputs.rust-overlay.overlays.default ];

  networking.hostName = hostname;
  networking.nftables.enable = true;
  networking.firewall = {
    enable = true;
    allowedTCPPorts = [ 22 80 443 ];
    logRefusedConnections = false;
  };

  time.timeZone      = "UTC";
  i18n.defaultLocale = "en_US.UTF-8";

  users.users = lib.mapAttrs (_username: account: {
    isNormalUser = true;
    description  = account.name;
    extraGroups  = [ "wheel" ];
    shell        = account.shell;
    openssh.authorizedKeys.keys = account.keys;
  }) cfg.accounts;

  programs.bash.enable = true;
  programs.zsh.enable  = true;
  programs.fish.enable = true;

  home-manager = {
    useGlobalPkgs       = true;
    useUserPackages     = true;
    backupFileExtension = "backup";

    extraSpecialArgs = {
      inherit hostname;
      isServer     = true;
      stateVersion = cfg.stateVersion;
    };

    users = lib.mapAttrs (username: account: { ... }: {
      imports = [ ./home.nix ];
      _module.args = {
        inherit username;
        fullName = account.name;
        email    = account.email;
        shell    = account.shell;
      };
    }) cfg.accounts;
  };

  security.sudo.wheelNeedsPassword = false;

  services = {
    # Key exchange is ML-KEM hybrid only. Host and user keys are ML-DSA
    # hybrid, with P-384 as a classical stopgap. No Ed25519, RSA or P-256.
    openssh = {
      enable = true;

      hostKeys = [
        { type = "mldsa44-ed25519"; path = "/etc/ssh/ssh_host_mldsa44_ed25519_key"; }
        { type = "ecdsa"; bits = 384; path = "/etc/ssh/ssh_host_ecdsa_p384_key"; }
      ];

      settings = {
        AllowTcpForwarding           = "local"; # dashboard tunnel
        HostKeyAlgorithms            = "ssh-mldsa44-ed25519,ecdsa-sha2-nistp384";
        KbdInteractiveAuthentication = false;
        KexAlgorithms                = [ "mlkem768x25519-sha256" ];
        PasswordAuthentication       = false;
        PermitRootLogin              = "no";
        PubkeyAcceptedAlgorithms     = "ssh-mldsa44-ed25519,ecdsa-sha2-nistp384";
      };
    };

    caddy = {
      enable = true;
      email  = cfg.acmeEmail;

      # P-384 leaf keys rather than Caddy's P-256 default.
      globalConfig = ''
        key_type p384
      '';

      # `/api/hook` goes straight to Woodpecker, which authenticates each
      # delivery with a per-repo signed token in the URL's query string.
      # Everything else needs a GitHub login through oauth2-proxy.
      #
      # Access log goes to the journal (capped), not the module's default file
      # in /var/log/caddy, which nothing would rotate. The hook token is
      # dropped from the logged URI.
      virtualHosts.${cfg.publicHostname} = {
        logFormat = ''
          output stderr
          format filter {
            wrap json
            fields {
              request>uri query {
                delete access_token
              }
            }
          }
        '';

        extraConfig = ''
          handle /api/hook {
            request_body {
              max_size 25MB
            }
            reverse_proxy 127.0.0.1:${toString config.multimeter.internal.woodpeckerPort}
          }
          handle {
            reverse_proxy 127.0.0.1:${toString config.multimeter.internal.dashboardPort}
          }
        '';
      };
    };
  };

  # SSH always has memory to log in with, as on bedrock.
  systemd.slices.ssh.sliceConfig = {
    MemoryAccounting = true;
    MemoryMin        = "512M";
  };
  systemd.services.sshd.serviceConfig.Slice = "ssh.slice";

  systemd.oomd = {
    enable            = true;
    enableRootSlice   = true;
    enableSystemSlice = true;
    enableUserSlices  = true;
  };

  environment.systemPackages = [ config.boot.kernelPackages.cpupower ] ++ (with pkgs; [
    bat
    curl
    duf
    dust
    fd
    git
    htop
    iotop-c
    jq
    lsof
    ncdu
    perf
    ripgrep
    sysstat
    tmux
    util-linux # taskset, lscpu
    vim
  ]);

  system.stateVersion = cfg.stateVersion;
}
