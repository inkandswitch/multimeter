# Team-only Woodpecker dashboard at https://<publicHostname>.
#
#   GitHub ──/api/hook──────────────────────────▶ Woodpecker (signed hook token)
#   browser ──everything else──▶ oauth2-proxy ──▶ Woodpecker (its own GitHub login)
#
# oauth2-proxy stands in front so that nobody reaches the Woodpecker web app
# or API without a GitHub login that passes the membership check below.
# Woodpecker then does its own login; both use the same GitHub OAuth app, so
# after the first authorization each is a redirect (plus one click on
# Woodpecker's "Sign in" when its session expires).
#
# Membership: one GitHub org (`read:org` scope only), plus an explicit
# username allowlist checked first. A repo-collaborator check would need the
# `repo` scope (read/write to every private repo the user can reach), so we
# don't use it.
{ config, lib, pkgs, ... }:
let
  cfg = config.multimeter;

  port         = 4180;
  cookieSecret = "/var/lib/multimeter/oauth2-proxy-cookie-secret";
in {
  options.multimeter.internal.dashboardPort = lib.mkOption {
    type     = lib.types.port;
    readOnly = true;
    internal = true;
    default  = port;
  };

  config = {
    # Only ever used on this host, so generated on first boot rather than
    # kept in sops. 32 characters: an AES-256 key for the session cookie.
    systemd.services.oauth2-proxy-cookie-secret = {
      description = "Generate the oauth2-proxy cookie secret on first boot";
      before      = [ "oauth2-proxy.service" ];
      requiredBy  = [ "oauth2-proxy.service" ];
      path        = [ pkgs.coreutils ];
      serviceConfig = {
        Type            = "oneshot";
        RemainAfterExit = true;
      };
      script = ''
        if [ ! -s ${cookieSecret} ]; then
          install -d -m 0700 ${dirOf cookieSecret}
          ( umask 077; tr -dc 'A-Za-z0-9' < /dev/urandom | head -c 32 > ${cookieSecret} )
        fi
      '';
    };

    services.oauth2-proxy = {
      enable   = true;
      provider = "github";

      clientID         = cfg.github.oauthClientId;
      clientSecretFile = config.sops.secrets."woodpecker/github-secret".path;
      cookie.secretFile = cookieSecret;

      httpAddress  = "http://127.0.0.1:${toString port}";
      redirectURL  = "https://${cfg.publicHostname}/oauth2/callback";
      reverseProxy = true;
      trustedProxyIP = [ "127.0.0.1/32" "::1/128" ]; # only Caddy may set X-Forwarded-*
      upstream     = [ "http://127.0.0.1:${toString config.multimeter.internal.woodpeckerPort}" ];

      # Don't re-show GitHub's consent screen on every login, and don't send
      # an HTTP Basic `Authorization` header that Woodpecker would see.
      approvalPrompt = "auto";
      passBasicAuth  = false;

      email.domains = [ "*" ]; # membership is decided by GitHub org / username
      github.org    = cfg.dashboard.githubOrg;

      extraConfig = {
        github-user          = cfg.dashboard.githubUsers;
        skip-provider-button = true; # straight to GitHub, no interstitial
      };
    };
  };
}
