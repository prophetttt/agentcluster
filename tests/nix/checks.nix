{
  pkgs,
  nixpkgs,
  system,
  mkAgent,
  mkAgentContainer,
}:
let
  runtime = mkAgent { inherit pkgs; } (import ./runtime/agent.nix { inherit pkgs; });
  single = mkAgent { inherit pkgs; } (import ./single/agent.nix { inherit pkgs; });
  folder = mkAgent { inherit pkgs; nixpkgsRev = nixpkgs.rev; } (import ./folder/agent.nix { inherit pkgs; });
  codexBundle = mkAgent { inherit pkgs; } {
    schemaVersion = 1;
    metadata = { name = "test-codex"; version = "1.0.0"; };
    engine = { type = "codex"; package = pkgs.codex; executable = "codex"; };
  };
  codexSystem = nixpkgs.lib.nixosSystem {
    inherit system;
    modules = [
      {
        boot.isContainer = true;
        system.stateVersion = "25.11";
        users.groups.agent = { };
        users.users.agent = { isNormalUser = true; group = "agent"; };
      }
      (import ../../src/codex-service.nix {
        inherit pkgs;
        bundle = codexBundle;
        settings = { environment = { }; gatewayUrl = "http://10.1.0.1:8787/providers/openai/v1"; };
      })
    ];
  };
  singleContainer = mkAgentContainer {
    bundle = single;
    stateVersion = "25.11";
    networkNamespace = "/run/netns/test";
  };
  folderContainer = mkAgentContainer {
    bundle = folder;
    stateVersion = "25.11";
    networkNamespace = "/run/netns/test";
    homePath = "/srv/agents/test/home";
    workspacePath = "/srv/agents/test/workspace";
    grants.source-code = {
      path = "/srv/projects/source";
      writable = false;
    };
  };
in
{
  codex-unit = pkgs.runCommand "codex-unit-check" {
    unit = pkgs.writeText "codex-agent@.service" codexSystem.config.systemd.units."codex-agent@.service".text;
  } ''
    test -x ${codexBundle}/bin/codex
    grep -q '^User=agent$' "$unit"
    grep -q '^RequiresMountsFor=.*workspace' "$unit"
    grep -q '^KillMode=control-group$' "$unit"
    touch "$out"
  '';
  bundle = pkgs.runCommand "agent-bundle-smoke" {
    nativeBuildInputs = [ pkgs.jq pkgs.python3 ];
  } ''
    test -x ${folder}/bin/curl
    test -x ${folder}/bin/jq
    jq -e '.schemaVersion == 1 and .skills[0].name == "review"' ${folder}/share/agentcluster/manifest.json
    jq -e '.softwareVersions.curl != "" and .softwareVersions.jq != "" and .nixpkgsRev != ""' ${folder}/share/agentcluster/manifest.json
    printf '```agentcluster-software-versions\ncurl = %s\njq = %s\n```\n' \
      "$(jq -r '.softwareVersions.curl' ${folder}/share/agentcluster/manifest.json)" \
      "$(jq -r '.softwareVersions.jq' ${folder}/share/agentcluster/manifest.json)" >AGENTS.md
    python3 ${../../nix/check-software-versions.py} ${folder}/share/agentcluster/manifest.json AGENTS.md
    touch $out
  '';
  user-listener =
    let web = builtins.head runtime.runtimeDefaults.network.ports; in
    assert web.name == "web" && web.container == 8080 && web.editable && web.environment == "PORT";
    pkgs.runCommand "test-user-listener" { } ''
      test -f ${runtime}/share/agentcluster/manifest.json
      touch "$out"
    '';
  single-file =
    assert singleContainer.autoStart == false;
    assert !singleContainer.privateNetwork;
    assert singleContainer.networkNamespace == "/run/netns/test";
    assert singleContainer.bindMounts == { };
    pkgs.runCommand "test-single-agent" { nativeBuildInputs = [ pkgs.jq ]; } ''
      test -x ${single}/bin/hello
      test -f ${single}/share/agentcluster/manifest.json
      jq -e '.schemaVersion == 1 and .metadata.name == "test-single-agent" and .skills == []' \
        ${single}/share/agentcluster/manifest.json
      touch "$out"
    '';

  folder =
    assert folderContainer.autoStart == false;
    assert !folderContainer.privateNetwork;
    assert folderContainer.networkNamespace == "/run/netns/test";
    assert folderContainer.bindMounts."/home/agent".hostPath == "/srv/agents/test/home";
    assert folderContainer.bindMounts."/workspace".hostPath == "/srv/agents/test/workspace";
    assert folderContainer.bindMounts."/mnt/source".hostPath == "/srv/projects/source";
    assert folderContainer.bindMounts."/mnt/source".isReadOnly;
    pkgs.runCommand "test-folder-agent" { nativeBuildInputs = [ pkgs.jq ]; } ''
      test -x ${folder}/bin/hello
      test -x ${folder}/bin/jq
      test -f ${folder}/share/agentcluster/AGENTS.md
      test -f ${folder}/share/agentcluster/skills/review/SKILL.md
      jq -e '.schemaVersion == 1 and .metadata.name == "test-folder-agent" and .skills[0].name == "review"' \
        ${folder}/share/agentcluster/manifest.json
      touch "$out"
    '';
}
