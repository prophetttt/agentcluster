{
  pkgs,
  mkAgent,
  mkAgentContainer,
}:
let
  single = mkAgent { inherit pkgs; } (import ./single/agent.nix { inherit pkgs; });
  folder = mkAgent { inherit pkgs; } (import ./folder/agent.nix { inherit pkgs; });
  singleContainer = mkAgentContainer {
    bundle = single;
    stateVersion = "25.11";
    bridge = "br-test";
  };
  folderContainer = mkAgentContainer {
    bundle = folder;
    stateVersion = "25.11";
    bridge = "br-test";
    homePath = "/srv/agents/test/home";
    workspacePath = "/srv/agents/test/workspace";
    grants.source-code = {
      path = "/srv/projects/source";
      writable = false;
    };
  };
in
{
  single-file =
    assert singleContainer.autoStart == false;
    assert singleContainer.privateNetwork;
    assert singleContainer.hostBridge == "br-test";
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
    assert folderContainer.privateNetwork;
    assert folderContainer.hostBridge == "br-test";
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
