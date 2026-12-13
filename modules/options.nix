# The `multimeter.*` option set: the only things that differ between hosts.
# Each `hosts/<name>.nix` sets these; the other modules consume them.
{ lib, ... }:
let
  inherit (lib) mkOption types;

  # Only key types sshd accepts (see common.nix): ML-DSA hybrid, or P-384 as a
  # classical stopgap. Ed25519, RSA and P-256 fail evaluation here rather than
  # silently failing to log in. Same rule as bedrock.
  sshKey = types.strMatching
    "(ssh-mldsa44-ed25519|ecdsa-sha2-nistp384) [A-Za-z0-9+/]+=*( .*)?";

  account = types.submodule {
    options = {
      name  = mkOption { type = types.str;           description = "Full name (GECOS + git author)."; };
      email = mkOption { type = types.str;           description = "Git author email."; };
      shell = mkOption { type = types.package;       description = "Login shell package (pkgs.fish, pkgs.zsh, pkgs.bash)."; };
      keys  = mkOption { type = types.listOf sshKey; description = "SSH public keys (ssh-mldsa44-ed25519 or ecdsa-sha2-nistp384)."; };
    };
  };
in {
  options.multimeter = {
    publicHostname = mkOption {
      type        = types.str;
      example     = "multimeter.inkandswitch.com";
      description = ''
        Public DNS name. Serves Woodpecker's webhook (`/api/hook`, open to
        GitHub) and the dashboard (behind oauth2-proxy).
      '';
    };

    deployHost = mkOption {
      type        = types.str;
      example     = "64.23.227.108";
      description = ''
        SSH destination the dev-shell commands (`deploy`, `ui`, …) use by
        default. Override per command with `MULTIMETER_HOST`.
      '';
    };

    acmeEmail = mkOption {
      type        = types.str;
      default     = "hello@brooklynzelenka.com";
      description = "Contact email for Let's Encrypt.";
    };

    accounts = mkOption {
      type        = types.attrsOf account;
      default     = { };
      description = ''
        Human accounts. Every entry gets a `wheel` Unix user with passwordless
        sudo, its SSH keys, and a home-manager profile. Also the set of people
        who can open the dashboard tunnel.
      '';
    };

    workDiskSize = mkOption {
      type        = types.str;
      default     = "60G";
      description = ''
        Size of the `/var/lib/multimeter-work` partition: job workspaces and
        caches. Fixed at install (disko); changing it means reinstalling.
      '';
    };

    github.oauthClientId = mkOption {
      type        = types.str;
      example     = "Ov23lizrHLXQFkgyiTZx";
      description = ''
        Client ID of the GitHub OAuth app used by Woodpecker and oauth2-proxy
        (public; the secret is in sops as `woodpecker/github-secret`). Its
        redirect URIs must list both `https://<publicHostname>/oauth2/callback`
        and `https://<publicHostname>/authorize`; GitHub matches them exactly.
      '';
    };

    dashboard = {
      githubOrg = mkOption {
        type        = types.str;
        example     = "inkandswitch";
        description = "GitHub org whose members may open the dashboard (oauth2-proxy can check one).";
      };

      githubUsers = mkOption {
        type        = types.listOf types.str;
        default     = [ ];
        description = "GitHub logins allowed in regardless of org membership.";
      };
    };

    woodpecker = {
      admins = mkOption {
        type        = types.listOf types.str;
        example     = [ "expede" ];
        description = "GitHub logins with Woodpecker admin rights.";
      };

      orgs = mkOption {
        type        = types.listOf types.str;
        example     = [ "automerge" "inkandswitch" ];
        description = "GitHub orgs whose members may log in to Woodpecker.";
      };

      maxTimeoutMinutes = mkOption {
        type        = types.ints.positive;
        default     = 300;
        description = "Upper bound repos may set as pipeline timeout. The `big` tier takes about 3 hours.";
      };
    };

    stateVersion = mkOption {
      type        = types.str;
      description = "NixOS + home-manager `stateVersion` (the release the host was first installed with).";
    };
  };
}
