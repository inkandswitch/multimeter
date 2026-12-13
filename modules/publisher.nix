# The publisher (milestone 5): turns benchmark results into PR comments.
#
#   bench VM (untrusted)                     host (trusted)
#   job writes $MULTIMETER_RESULTS ──share──▶ results tmpfs (bounded)
#                                               │ VM powers off: microvm@bench
#                                               ▼ moves it here (vm.nix)
#                                            spool/<time>/files/   job output
#                                            spool/<time>/vm.json  host's note
#                                               │
#                                               ▼
#                                            multimeter-publisher
#                                              Woodpecker API: which job?
#                                              validate, upload to Spaces
#                                              comment + check as the GitHub App
#                                              (and "queued"/"running" before)
#
# Everything under `files/` is hostile input. Which repo, PR and commits a
# spool entry belongs to comes from Woodpecker (the workflow our agent ran
# between the times in `vm.json`), never from the job's files. See
# services/publisher.
{ config, lib, pkgs, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.multimeter;
  pub = cfg.publisher;

  state = "/var/lib/multimeter-publisher";
  spool = "${state}/spool";

  package = pkgs.rustPlatform.buildRustPackage {
    pname   = "multimeter-publisher";
    version = "0.1.0";
    src     = ../services/publisher;
    cargoLock.lockFile = ../services/publisher/Cargo.lock;
    # rustls' crypto (aws-lc-rs: hybrid post-quantum key exchange by
    # default); nixpkgs links it against the system aws-lc.
    nativeBuildInputs = [ pkgs.pkg-config ];
    buildInputs       = [ pkgs.aws-lc ];
    meta.mainProgram  = "multimeter-publisher";
  };

  secret = name: config.sops.secrets.${name}.path;
in {
  options.multimeter.internal.publisherSpool = mkOption {
    type     = types.str;
    readOnly = true;
    internal = true;
    default  = spool;
  };

  options.multimeter.publisher = {
    enable = mkOption {
      type        = types.bool;
      default     = cfg.vm.enable;
      description = "Post results from the bench VM (needs the VM's results share).";
    };

    githubAppId = mkOption {
      type        = types.ints.positive;
      example     = 6184620;
      description = "The GitHub App that comments on PRs. Its RS256 signing key (GitHub calls it the private key) is in sops (`github-app/private-key`).";
    };

    discord = lib.mkEnableOption ''
      Discord notifications (webhook in sops as `discord/webhook`): runs
      waiting for approval, failures, and PRs that made benchmarks slower
    '';

    commentWorkflows = mkOption {
      type        = types.listOf (types.strMatching "[A-Za-z0-9_-]+");
      default     = [ "bench" ];
      description = ''
        Workflows (pipeline file names) that get a PR comment and a
        `multimeter / <name>` check while they run: waiting for approval,
        queued, running, then the results.
      '';
    };

    historyWorkflows = mkOption {
      type        = types.listOf (types.strMatching "[A-Za-z0-9_-]+");
      default     = [ "nightly" ];
      description = ''
        Workflows whose successful runs on the default branch build a
        history: a trend page per repo and workflow at
        `history/<repo>/<workflow>/index.html` on Spaces.
      '';
    };

    spaces = {
      bucket = mkOption {
        type        = types.str;
        example     = "multimeter-artifacts";
        description = "DigitalOcean Spaces bucket for graphs and reports (listing restricted; files are public).";
      };

      region = mkOption {
        type        = types.str;
        example     = "sfo3";
        description = "The bucket's region.";
      };
    };
  };

  config = lib.mkMerge [
    {
      users.groups.multimeter-publisher = { };
      users.users.multimeter-publisher = {
        isSystemUser = true;
        group        = "multimeter-publisher";
        home         = "/var/empty";
      };

      systemd.tmpfiles.rules = [
        "d ${state}      0700 multimeter-publisher multimeter-publisher -"
        "d ${spool}      0700 multimeter-publisher multimeter-publisher -"
        "d ${state}/work 0700 multimeter-publisher multimeter-publisher -"
        "d ${state}/history 0700 multimeter-publisher multimeter-publisher -"
      ];
    }

    (lib.mkIf pub.enable {
      systemd.services.multimeter-publisher = {
        description = "Post benchmark results to pull requests";
        wantedBy    = [ "multi-user.target" ];
        wants       = [ "network-online.target" ];
        after       = [ "network-online.target" "woodpecker-server.service" ];

        serviceConfig = {
          ExecStart = lib.escapeShellArgs [
            (lib.getExe package)
            "--spool"             spool
            "--work"              "${state}/work"
            "--woodpecker"        "http://127.0.0.1:${toString cfg.internal.woodpeckerPort}"
            "--woodpecker-token"  "%d/woodpecker-token"
            "--public-url"        "https://${cfg.publicHostname}"
            "--agent-token"       "%d/agent-token"
            "--repos"             cfg.internal.reposFile
            "--github-app-id"     (toString pub.githubAppId)
            "--github-key"        "%d/github-key"
            "--aws"               (lib.getExe pkgs.awscli2)
            "--spaces-bucket"     pub.spaces.bucket
            "--spaces-region"     pub.spaces.region
            "--spaces-access-key" "%d/spaces-access-key"
            "--spaces-secret-key" "%d/spaces-secret-key"
            "--comment-workflows" (lib.concatStringsSep "," pub.commentWorkflows)
            "--history-workflows" (lib.concatStringsSep "," pub.historyWorkflows)
            "--history"           "${state}/history"
          ] + lib.optionalString pub.discord " --discord-webhook %d/discord-webhook";
          Restart    = "on-failure";
          RestartSec = "30s";

          User  = "multimeter-publisher";
          Group = "multimeter-publisher";
          # The agent token identifies the VM's agent in Woodpecker's records;
          # the admin API token could read it anyway.
          LoadCredential = [
            "agent-token:${secret "woodpecker/agent-token"}"
            "github-key:${secret "github-app/private-key"}"
            "spaces-access-key:${secret "spaces/access-key"}"
            "spaces-secret-key:${secret "spaces/secret-key"}"
            "woodpecker-token:${secret "woodpecker/api-token"}"
          ] ++ lib.optional pub.discord "discord-webhook:${secret "discord/webhook"}";

          ReadWritePaths          = [ state ];
          CapabilityBoundingSet   = "";
          LockPersonality         = true;
          NoNewPrivileges         = true;
          PrivateDevices          = true;
          PrivateTmp              = true;
          ProtectClock            = true;
          ProtectControlGroups    = true;
          ProtectHome             = true;
          ProtectHostname         = true;
          ProtectKernelLogs       = true;
          ProtectKernelModules    = true;
          ProtectKernelTunables   = true;
          ProtectSystem           = "strict";
          RestrictAddressFamilies = [ "AF_INET" "AF_INET6" "AF_UNIX" ]; # Woodpecker on loopback; GitHub, Spaces
          RestrictNamespaces      = true;
          RestrictRealtime        = true;
          SystemCallArchitectures = "native";
          SystemCallFilter        = [ "@system-service" "~@privileged" "~@resources" ];
        };
      };
    })
  ];
}
