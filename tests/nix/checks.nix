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
  codexRuntimeBundle = mkAgent { inherit pkgs; } {
    schemaVersion = 1;
    metadata = { name = "test-codex-runtime"; version = "1.0.0"; };
    engine = { type = "codex"; package = pkgs.codex; executable = "codex"; };
    llm = { mode = "runtime"; model = "gpt-5.2"; };
  };
  codexBuiltinBundle = mkAgent { inherit pkgs; } {
    schemaVersion = 1;
    metadata = { name = "test-codex-builtin"; version = "1.0.0"; };
    engine = { type = "codex"; package = pkgs.codex; executable = "codex"; };
    llm = { mode = "builtin"; };
  };
  mkCodexSystem = bundle: settings: nixpkgs.lib.nixosSystem {
    inherit system;
    modules = [
      {
        boot.isContainer = true;
        system.stateVersion = "25.11";
        users.groups.agent = { };
        users.users.agent = { isNormalUser = true; group = "agent"; };
      }
      (import ../../src/codex-service.nix {
        inherit pkgs bundle settings;
      })
    ];
  };
  codexSystem = mkCodexSystem codexBundle {
    environment = { };
    llmMode = "gateway";
    gatewayUrl = "http://10.1.0.1:8787/providers/openai/v1";
  };
  codexRuntimeSystem = mkCodexSystem codexRuntimeBundle {
    environment = { };
    llmMode = "runtime";
  };
  codexBuiltinSystem = mkCodexSystem codexBuiltinBundle {
    environment = { };
    llmMode = "builtin";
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
    sharedUnit = pkgs.writeText "codex-shared.service" codexSystem.config.systemd.units."codex-shared.service".text;
  } ''
    test -x ${codexBundle}/bin/codex
    grep -q '^User=agent$' "$unit"
    grep -q '^RequiresMountsFor=.*workspace' "$unit"
    grep -q '^KillMode=control-group$' "$unit"
    grep -q 'AGENTCLUSTER_GATEWAY_URL=' "$unit"
    exec_script="$(sed -n 's/^ExecStart=\([^ ]*\).*/\1/p' "$unit")"
    grep -q 'model_provider="cluster"' "$exec_script"
    grep -q '^RuntimeDirectory=ac-shared$' "$sharedUnit"
    shared_script="$(sed -n 's/^ExecStart=\([^ ]*\).*/\1/p' "$sharedUnit")"
    grep -q 'model_provider="cluster"' "$shared_script"
    ! grep -q 'AGENTCLUSTER_RUN_TOKEN' "$shared_script"
    touch "$out"
  '';
  codex-runtime-unit = pkgs.runCommand "codex-runtime-unit-check" {
    unit = pkgs.writeText "codex-agent-runtime@.service" codexRuntimeSystem.config.systemd.units."codex-agent@.service".text;
  } ''
    test -x ${codexRuntimeBundle}/bin/codex
    grep -q '^EnvironmentFile=/opt/agentcluster.env$' "$unit"
    ! grep -q 'AGENTCLUSTER_GATEWAY_URL' "$unit"
    exec_script="$(sed -n 's/^ExecStart=\([^ ]*\).*/\1/p' "$unit")"
    grep -q 'AGENTCLUSTER_LLM_API_URL' "$exec_script"
    grep -q 'AGENTCLUSTER_LLM_API_KEY' "$exec_script"
    grep -q 'model_provider="runtime"' "$exec_script"
    ! grep -q 'AGENTCLUSTER_GATEWAY_URL' "$exec_script"
    ! grep -q '\.token' "$exec_script"
    touch "$out"
  '';
  codex-builtin-unit = pkgs.runCommand "codex-builtin-unit-check" {
    unit = pkgs.writeText "codex-agent-builtin@.service" codexBuiltinSystem.config.systemd.units."codex-agent@.service".text;
  } ''
    test -x ${codexBuiltinBundle}/bin/codex
    ! grep -q 'AGENTCLUSTER_GATEWAY_URL' "$unit"
    exec_script="$(sed -n 's/^ExecStart=\([^ ]*\).*/\1/p' "$unit")"
    grep -q 'codex app-server' "$exec_script"
    ! grep -q 'model_provider=' "$exec_script"
    ! grep -q 'AGENTCLUSTER_GATEWAY_URL' "$exec_script"
    ! grep -q '\.token' "$exec_script"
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
