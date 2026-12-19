self: { config, lib, pkgs, ... }:
let
  cfg = config.services.agentcluster;
  package = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
  routes = lib.mapAttrs (_: agent: "http://${agent.address}:8081/v1") cfg.agents;
in {
  options.services.agentcluster = {
    enable = lib.mkEnableOption "agentcluster";
    port = lib.mkOption { type = lib.types.port; default = 8080; };
    externalInterface = lib.mkOption { type = lib.types.str; example = "ens3"; description = "Host interface used for container outbound NAT."; };
    agents = lib.mkOption {
      default = {};
      type = lib.types.attrsOf (lib.types.submodule {
        options = {
          address = lib.mkOption { type = lib.types.str; example = "10.231.1.2"; };
          hostAddress = lib.mkOption { type = lib.types.str; example = "10.231.1.1"; };
          environmentFile = lib.mkOption { type = lib.types.nullOr lib.types.str; default = null; description = "Host runtime env file with LLM_BASE_URL and LLM_API_KEY; null enables mock mode."; };
        };
      });
    };
  };
  config = lib.mkIf cfg.enable {
    assertions = [ { assertion = cfg.agents != {}; message = "agentcluster needs at least one agent"; }
      { assertion = builtins.all (name: builtins.match "[a-z][a-z0-9-]{0,10}" name != null) (builtins.attrNames cfg.agents); message = "Agent names must be 1–11 lowercase letters/digits/hyphens, starting with a letter."; }
    ];
    networking.nat = { enable = true; externalInterface = cfg.externalInterface; internalInterfaces = [ "ve-+" ]; };
    systemd.services.agentcluster = {
      wantedBy = [ "multi-user.target" ];
      after = [ "network.target" ];
      environment.AGENTCLUSTER_AGENTS = builtins.toJSON routes;
      serviceConfig = {
        ExecStart = "${package}/bin/agentcluster gateway --port ${toString cfg.port}";
        DynamicUser = true;
        NoNewPrivileges = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        Restart = "on-failure";
      };
    };
    containers = lib.mapAttrs (name: agent: {
      autoStart = true;
      privateNetwork = true;
      inherit (agent) hostAddress;
      localAddress = agent.address;
      bindMounts = lib.optionalAttrs (agent.environmentFile != null) {
        "/run/agentcluster.env" = { hostPath = agent.environmentFile; isReadOnly = true; };
      };
      config = { pkgs, ... }: {
        system.stateVersion = "26.05";
        networking.firewall.allowedTCPPorts = [ 8081 ];
        networking.useHostResolvConf = lib.mkForce false;
        services.resolved.enable = true;
        environment.systemPackages = [ pkgs.git pkgs.curl pkgs.python3 ];
        systemd.services.agentcluster-worker = {
          wantedBy = [ "multi-user.target" ];
          after = [ "network-online.target" ];
          wants = [ "network-online.target" ];
          environment.AGENT_ID = name;
          serviceConfig = {
            ExecStart = "${package}/bin/agentcluster worker --host 0.0.0.0 --port 8081";
            EnvironmentFile = lib.optional (agent.environmentFile != null) "/run/agentcluster.env";
            DynamicUser = true;
            StateDirectory = "agentcluster";
            WorkingDirectory = "/var/lib/agentcluster";
            NoNewPrivileges = true;
            ProtectSystem = "strict";
            ProtectHome = true;
            Restart = "on-failure";
          };
        };
      };
    }) cfg.agents;
  };
}
