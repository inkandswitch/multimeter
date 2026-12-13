# Woodpecker server, and where the benchmark agent runs.
#
#   GitHub ──https──▶ Caddy ──/api/hook──────────────▶ server 127.0.0.1:8000
#   team   ──https──▶ Caddy ──▶ oauth2-proxy (:4180) ──▶       │ gRPC :9000
#                                                               ▼
#                     agent `bench` (agent.nix): on the host, or in the
#                     bench microVM when `multimeter.vm.enable` (vm.nix)
#
# Secrets reach the services through systemd credentials (`%d/…`), read by
# Woodpecker's `*_FILE` variables: never in the Nix store or the environment.
#
# The agent authenticates with its own token (Settings → Agents → Add agent,
# kept in sops), not a shared secret. The server has no shared secret at all,
# so it accepts no other agent: no new registrations, no stale entries.
{ config, lib, pkgs, ... }:
let
  cfg = config.multimeter;

  httpPort = 8000;
  grpcPort = 9000;

  # A copy of the sops token in a directory of its own, so vm.nix can share
  # exactly this, read-only (sops-nix's own file is a symlink into /run).
  agentToken = "/var/lib/multimeter/agent/token";
in {
  options.multimeter.internal = {
    woodpeckerPort = lib.mkOption { type = lib.types.port; readOnly = true; internal = true; default = httpPort; };
    grpcPort       = lib.mkOption { type = lib.types.port; readOnly = true; internal = true; default = grpcPort; };
    agentToken     = lib.mkOption { type = lib.types.str;  readOnly = true; internal = true; default = agentToken; };
  };

  config = {
    services.woodpecker-server = {
      enable = true;

      environment = {
        # Public URL: the dashboard (behind oauth2-proxy, see dashboard.nix),
        # the OAuth callback, webhook registration and GitHub "Details" links.
        WOODPECKER_HOST        = "https://${cfg.publicHostname}";
        WOODPECKER_SERVER_ADDR = "127.0.0.1:${toString httpPort}";

        # All interfaces, so the microVM can reach it over its tap; the
        # firewall admits it only from the loopback and that tap (vm.nix).
        WOODPECKER_GRPC_ADDR = ":${toString grpcPort}";

        WOODPECKER_GITHUB             = "true";
        WOODPECKER_GITHUB_CLIENT      = cfg.github.oauthClientId;
        WOODPECKER_GITHUB_SECRET_FILE = "%d/github-secret";

        # Who may log in and administer. Org members can register; nobody
        # else can.
        WOODPECKER_ADMIN = lib.concatStringsSep "," cfg.woodpecker.admins;
        WOODPECKER_OPEN  = "true";
        WOODPECKER_ORGS  = lib.concatStringsSep "," cfg.woodpecker.orgs;
        WOODPECKER_AUTHENTICATE_PUBLIC_REPOS = "true";

        # Defaults for newly activated repos (each can change them). PRs from
        # branches of the repo itself (only people with write access can push
        # there) run on their own, as with Autometer; PRs from forks wait for
        # approval by someone with write access. Turn PRs on per repo.
        WOODPECKER_DEFAULT_ALLOW_PULL_REQUESTS            = "false";
        WOODPECKER_DEFAULT_APPROVAL_MODE                  = "forks";
        WOODPECKER_DEFAULT_CANCEL_PREVIOUS_PIPELINE_EVENTS = "pull_request";
        WOODPECKER_MAX_PIPELINE_TIMEOUT                   = toString cfg.woodpecker.maxTimeoutMinutes;

        # Only our own agent; no privileged plugins; no phoning home.
        WOODPECKER_DISABLE_USER_AGENT_REGISTRATION = "true";
        WOODPECKER_DISABLE_VERSION_CHECK           = "true";
        WOODPECKER_PLUGINS_PRIVILEGED              = "";
      };
    };

    # sops-nix decrypts during activation, before services (re)start.
    systemd.services.woodpecker-server.serviceConfig.LoadCredential = [
      "github-secret:${config.sops.secrets."woodpecker/github-secret".path}"
    ];

    # Milestones 1–2: the agent runs on the host. vm.nix turns this off and
    # runs the same agent inside the microVM instead.
    multimeter.agent = {
      enable     = lib.mkDefault (!cfg.vm.enable);
      name       = "${config.networking.hostName}-bench-host";
      server     = "127.0.0.1:${toString grpcPort}";
      secretFile = config.sops.secrets."woodpecker/agent-token".path;
    };
  };
}
