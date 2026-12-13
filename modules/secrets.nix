# Secrets with sops-nix, as in Autometer.
#
# Only ciphertext (`secrets/multimeter.yaml`) enters the Nix store. The host
# decrypts it at activation with its age identity, which provisioning uploads
# to `/var/lib/sops-nix/key.txt` (see README § Secrets).
#
# Recipients are hybrid post-quantum age keys (`age1pq1…`, ML-KEM-768 +
# X25519), not plain X25519. sops ≥ 3.13 and sops-nix (which pins sops
# 3.13.3) parse both the recipients and the `AGE-SECRET-KEY-PQ-1…` identities.
#
# Every secret here is root-owned; services receive them as systemd
# credentials (`LoadCredential`), so no service user needs to read /run/secrets.
{ config, lib, ... }:
let
  sopsFile = ../secrets/multimeter.yaml;
in {
  sops = {
    defaultSopsFile = lib.mkIf (builtins.pathExists sopsFile) sopsFile;
    age.keyFile = "/var/lib/sops-nix/key.txt";

    secrets = {
      # The GitHub OAuth app's secret (Woodpecker and oauth2-proxy). Its
      # client ID is public: `multimeter.github.oauthClientId`.
      "woodpecker/github-secret" = { restartUnits = [ "oauth2-proxy.service" "woodpecker-server.service" ]; };

      # The bench agent's own token: Woodpecker → Settings → Agents → Add
      # agent. Revoke it there; the server accepts no other agent.
      "woodpecker/agent-token" = { restartUnits = [ "multimeter-publisher.service" ]; };

      # The publisher (publisher.nix), which reads them at startup: restart
      # it when one changes. Woodpecker has no read-only tokens: api-token
      # is an admin's personal token (User settings → CLI & API).
      "woodpecker/api-token"   = { restartUnits = [ "multimeter-publisher.service" ]; };
      "github-app/private-key" = { restartUnits = [ "multimeter-publisher.service" ]; };
      "spaces/access-key"      = { restartUnits = [ "multimeter-publisher.service" ]; };
      "spaces/secret-key"      = { restartUnits = [ "multimeter-publisher.service" ]; };

      # Anyone holding it can post to the channel.
      "discord/webhook" = lib.mkIf config.multimeter.publisher.discord {
        restartUnits = [ "multimeter-publisher.service" ];
      };
    };
  };

  assertions = [
    {
      assertion = builtins.pathExists sopsFile;
      message = "Create secrets/multimeter.yaml with sops and `git add` it; see README § Secrets.";
    }
  ];
}
