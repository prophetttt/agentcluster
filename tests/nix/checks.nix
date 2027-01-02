{ pkgs, mkEnvironment }:
let
  build = mkEnvironment { inherit pkgs; };
  spec = import ./environment/agent.nix { inherit pkgs; };
  environment = build spec;
  rejected = extra: !(builtins.tryEval (build (spec // extra))).success;
in
assert rejected { harness = {}; };
assert rejected { metadata = spec.metadata // { instructions = "test"; }; };
assert rejected { software = [ pkgs.hello ]; };
assert rejected { stdioMcp = [ { name = "other"; package = pkgs.hello; executable = "hello"; } ]; };
{
  standalone-environment = pkgs.runCommand "standalone-environment" { } ''
    test -x ${environment}/bin/jq
    test ! -e ${environment}/bin/codex
    test ! -e ${environment}/share/agentcluster/skills
    echo '{"jsonrpc":"2.0","method":"tools/list","id":42}' |
      ${environment}/bin/ac-mcp-probe -c '.id' | grep -qx 42
    ${environment}/bin/jq -e '.schemaVersion == 2 and (.softwareVersions.jq | length > 0) and .stdioMcp[0].name == "probe" and (has("engine") | not) and (has("llm") | not)' ${environment}/share/agentcluster/manifest.json
    touch "$out"
  '';
}
