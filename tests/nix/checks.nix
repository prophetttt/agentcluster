{ pkgs, mkEnvironment }:
let
  environment = mkEnvironment { inherit pkgs; } (import ./environment/agent.nix { inherit pkgs; });
in
{
  standalone-environment = pkgs.runCommand "standalone-environment" { } ''
    test -x ${environment}/bin/jq
    echo '{"jsonrpc":"2.0","method":"tools/list","id":42}' |
      ${environment}/bin/ac-mcp-probe -c '.id' | grep -qx 42
    ${environment}/bin/jq -e '.schemaVersion == 2 and (.softwareVersions.jq | length > 0) and .stdioMcp[0].name == "probe" and (has("engine") | not) and (has("llm") | not)' ${environment}/share/agentcluster/manifest.json
    touch "$out"
  '';
}
