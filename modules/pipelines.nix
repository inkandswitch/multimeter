# Pipelines: projects own them, multimeter owns the rules.
#
# Each project keeps `.woodpecker/*.yaml` next to its code. Woodpecker's
# config extension (exclusive mode) never reads them from the commit being
# built; it asks multimeter-config-extension, which reads them from the
# project's default branch (like GitHub's `pull_request_target`), checks them
# against multimeter's rules, and returns its own normalised JSON:
#
#   GitHub ◀─git─ multimeter-config-extension (127.0.0.1:8070) ◀── Woodpecker
#                   only repos listed in repos/<name>.nix
#                   strict YAML, allowlisted keys, `image: multimeter`, no
#                   plugins/services/secrets/CI_* overrides, `$` escaped
#
# So a pull request cannot change its own pipeline, pick another shell, or
# set the CI_* variables the step shell trusts. See
# services/config-extension/src/policy.rs for the rules.
{ config, lib, pkgs, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.multimeter;

  port = 8070;

  repo = types.submodule {
    options.github = mkOption {
      type        = types.strMatching "[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+";
      example     = "automerge/automerge";
      description = "GitHub `owner/name`. Its pipelines are read from its default branch.";
    };

    options.pipelineBranch = mkOption {
      type        = types.nullOr (types.strMatching "[A-Za-z0-9_./-]+");
      default     = null;
      example     = "multimeter-bench";
      description = ''
        Read pipelines from this branch instead of the default branch: to try
        a new pipeline before it is merged. Temporary; anyone who can push
        to the branch decides what runs.
      '';
    };
  };

  reposFile = pkgs.writeText "multimeter-repos.json"
    (builtins.toJSON (map (r: lib.toLower r.github) (lib.attrValues cfg.repos)));

  pipelineBranches = lib.listToAttrs (map
    (r: lib.nameValuePair (lib.toLower r.github) r.pipelineBranch)
    (lib.filter (r: r.pipelineBranch != null) (lib.attrValues cfg.repos)));
  branchesFile = pkgs.writeText "multimeter-pipeline-branches.json" (builtins.toJSON pipelineBranches);

  extension = pkgs.rustPlatform.buildRustPackage {
    pname   = "multimeter-config-extension";
    version = "0.2.0";
    src     = ../services/config-extension;
    cargoLock.lockFile = ../services/config-extension/Cargo.lock;
    nativeCheckInputs = [ pkgs.git ]; # the fetch tests use local repos
    meta.mainProgram  = "multimeter-config-extension";
  };
in {
  options.multimeter.internal.reposFile = mkOption {
    type     = types.path;
    readOnly = true;
    internal = true;
    default  = reposFile;
  };

  options.multimeter.repos = mkOption {
    type        = types.attrsOf repo;
    default     = { };
    description = "Repos multimeter runs pipelines for, keyed by a short name. Anything else gets no pipelines.";
  };

  config = {
    systemd.services.multimeter-config-extension = {
      description = "Serve checked pipeline definitions to Woodpecker";
      wantedBy    = [ "multi-user.target" ];
      wants       = [ "network-online.target" ];
      after       = [ "network-online.target" ];
      path        = [ pkgs.git ];
      before      = [ "woodpecker-server.service" ];
      serviceConfig = {
        ExecStart = "${lib.getExe extension} --listen 127.0.0.1:${toString port} --repos ${reposFile} --cache /var/cache/multimeter-config-extension"
          + lib.optionalString (pipelineBranches != { }) " --pipeline-branches ${branchesFile}";
        Restart   = "on-failure";
        CacheDirectory = "multimeter-config-extension";

        DynamicUser             = true;
        CapabilityBoundingSet   = "";
        LockPersonality         = true;
        MemoryDenyWriteExecute  = true;
        NoNewPrivileges         = true;
        PrivateDevices          = true;
        PrivateTmp              = true;
        PrivateUsers            = true;
        ProtectClock            = true;
        ProtectControlGroups    = true;
        ProtectHome             = true;
        ProtectHostname         = true;
        ProtectKernelLogs       = true;
        ProtectKernelModules    = true;
        ProtectKernelTunables   = true;
        ProtectSystem           = "strict";
        RestrictAddressFamilies = [ "AF_INET" "AF_INET6" "AF_UNIX" ]; # serve on loopback, fetch from GitHub
        RestrictNamespaces      = true;
        RestrictRealtime        = true;
        SystemCallArchitectures = "native";
        SystemCallFilter        = [ "@system-service" "~@privileged" "~@resources" ];
      };
    };

    services.woodpecker-server.environment = {
      WOODPECKER_CONFIG_EXTENSION_ENDPOINT  = "http://127.0.0.1:${toString port}/config";
      WOODPECKER_CONFIG_EXTENSION_EXCLUSIVE = "true";
      WOODPECKER_CONFIG_EXTENSION_NETRC     = "false";
      # Extensions may only be contacted on loopback (the default allows only
      # public hosts).
      WOODPECKER_EXTENSIONS_ALLOWED_HOSTS   = "loopback";
    };
  };
}
