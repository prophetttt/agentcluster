{ pkgs, bundle, settings }:
let
  listener = settings.listener;
  argsStr = pkgs.lib.escapeShellArgs (listener.args or [ ]);
  startScript = pkgs.writeShellScript "start-agentcluster-listener" ''
    set -eu
    test -S /run/agentcluster/listener.sock
    if [ -r /run/agentcluster/resume-cursor ]; then
      AGENTCLUSTER_RESUME_CURSOR="$(cat /run/agentcluster/resume-cursor)"
      export AGENTCLUSTER_RESUME_CURSOR
    fi
    exec ${bundle}/bin/${listener.executable} ${argsStr}
  '';
in
{
  systemd.services."agentcluster-listener" = {
    description = "Agentcluster Resident Listener (${listener.key})";
    after = [ "network-online.target" "local-fs.target" ];
    wants = [ "network-online.target" ];
    unitConfig = {
      RequiresMountsFor = [ "/home/agent" ];
      StartLimitIntervalSec = listener.restartSec * 6;
      StartLimitBurst = 5;
    };
    path = [ bundle pkgs.coreutils pkgs.bash ];
    environment = settings.environment // {
      HOME = "/home/agent";
      AGENTCLUSTER_LISTENER_KEY = listener.key;
      AGENTCLUSTER_LISTENER_SOCKET = "/run/agentcluster/listener.sock";
      AGENTCLUSTER_SOURCE_CREDENTIAL_FILE = "/run/agentcluster/credential";
    };
    serviceConfig = {
      EnvironmentFile = "/opt/agentcluster.env";
      User = "agent";
      Group = "agent";
      WorkingDirectory = "/home/agent";
      RuntimeDirectory = "ac-listener";
      RuntimeDirectoryMode = "0700";
      UMask = "0077";
      Restart = "always";
      RestartSec = listener.restartSec;
      KillMode = "control-group";
      TimeoutStopSec = 10;
      NoNewPrivileges = true;
      ExecStart = "${startScript}";
    };
  };
}
