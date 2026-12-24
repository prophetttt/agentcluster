{ pkgs, bundle, settings }:
let
  llmMode = settings.llmMode or "gateway";
  startScript =
    if llmMode == "runtime" then
      pkgs.writeShellScript "start-codex-runtime" ''
        set -eu
        export CODEX_HOME="$RUNTIME_DIRECTORY"
        test -n "''${AGENTCLUSTER_LLM_API_URL:-}"
        test -n "''${AGENTCLUSTER_LLM_API_KEY:-}"
        WIRE_API="''${AGENTCLUSTER_LLM_WIRE_API:-responses}"
        for item in skills AGENTS.md; do
          source="${bundle}/share/agentcluster/$item"
          if test -e "$source"; then ln -s "$source" "$CODEX_HOME/$item"; fi
        done
        exec ${bundle}/bin/codex app-server --listen "unix://$CODEX_HOME/rpc.sock" \
          -c 'model_provider="runtime"' \
          -c 'model_providers.runtime.name="Runtime LLM"' \
          -c "model_providers.runtime.base_url=\"$AGENTCLUSTER_LLM_API_URL\"" \
          -c 'model_providers.runtime.env_key="AGENTCLUSTER_LLM_API_KEY"' \
          -c "model_providers.runtime.wire_api=\"$WIRE_API\"" \
          -c 'shell_environment_policy.exclude=["AGENTCLUSTER_LLM_API_KEY","OPENAI_API_KEY"]'
      ''
    else if llmMode == "builtin" then
      pkgs.writeShellScript "start-codex-builtin" ''
        set -eu
        export CODEX_HOME="$RUNTIME_DIRECTORY"
        for item in skills AGENTS.md; do
          source="${bundle}/share/agentcluster/$item"
          if test -e "$source"; then ln -s "$source" "$CODEX_HOME/$item"; fi
        done
        exec ${bundle}/bin/codex app-server --listen "unix://$CODEX_HOME/rpc.sock"
      ''
    else
      pkgs.writeShellScript "start-codex" ''
        set -eu
        export CODEX_HOME="$RUNTIME_DIRECTORY"
        AGENTCLUSTER_RUN_TOKEN="$(cat "/run/agentcluster/runs/$1.token")"
        test -n "$AGENTCLUSTER_RUN_TOKEN"
        export AGENTCLUSTER_RUN_TOKEN
        for item in skills AGENTS.md; do
          source="${bundle}/share/agentcluster/$item"
          if test -e "$source"; then ln -s "$source" "$CODEX_HOME/$item"; fi
        done
        exec ${bundle}/bin/codex app-server --listen "unix://$CODEX_HOME/rpc.sock" \
          -c 'model_provider="cluster"' \
          -c 'model_providers.cluster.name="Agentcluster"' \
          -c "model_providers.cluster.base_url=\"$AGENTCLUSTER_GATEWAY_URL\"" \
          -c 'model_providers.cluster.env_key="AGENTCLUSTER_RUN_TOKEN"' \
          -c 'model_providers.cluster.wire_api="responses"' \
          -c 'shell_environment_policy.exclude=["AGENTCLUSTER_RUN_TOKEN"]'
      '';
in
{
  systemd.tmpfiles.rules = [ "d /workspace 0750 agent agent - -" ];
  systemd.services."codex-agent@" = {
    description = "Codex App Server for Run %i";
    after = [ "network-online.target" "local-fs.target" ];
    wants = [ "network-online.target" ];
    unitConfig.RequiresMountsFor = [ "/workspace" "/home/agent" ];
    path = [ bundle pkgs.coreutils pkgs.bash pkgs.git pkgs.bubblewrap ];
    environment =
      settings.environment
      // { HOME = "/home/agent"; }
      // pkgs.lib.optionalAttrs (llmMode == "gateway") {
        AGENTCLUSTER_GATEWAY_URL = settings.gatewayUrl;
      };
    serviceConfig = {
      EnvironmentFile = "/opt/agentcluster.env";
      User = "agent";
      Group = "agent";
      WorkingDirectory = "/workspace";
      RuntimeDirectory = "ac-%i";
      RuntimeDirectoryMode = "0700";
      UMask = "0077";
      Restart = "no";
      KillMode = "control-group";
      TimeoutStopSec = 10;
      NoNewPrivileges = true;
      ExecStart = "${startScript} %i";
    };
  };
}
