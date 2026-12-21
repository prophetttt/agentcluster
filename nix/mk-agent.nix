{
  pkgs,
  nixpkgsRev ? null,
}:
definition:
let
  inherit (pkgs) lib;
  spec =
    (lib.evalModules {
      modules = [
        ./agent-module.nix
        { config = definition; }
      ];
    }).config;
  inherit (spec)
    metadata
    engine
    skills
    software
    ;
  skillNames = map (s: s.name) skills;
  validEnv =
    key:
    builtins.match "[A-Za-z_][A-Za-z0-9_]*" key != null
    &&
      builtins.match "(AGENTCLUSTER_.*|CODEX_HOME|HOME|PATH|GATEWAY_TOKEN_FILE|AGENT_INSTANCE_ID|AGENT_RUN_ID)" key
      == null;
  envKeys =
    builtins.attrNames spec.environment
    ++ builtins.attrNames spec.secrets
    ++ map (db: db.env) spec.databases;
  manifest = pkgs.writeTextDir "share/agentcluster/manifest.json" (
    builtins.toJSON (
      spec
      // {
        inherit nixpkgsRev;
        engine = engine // {
          package = lib.getName engine.package;
          version = lib.getVersion engine.package;
        };
        software = map lib.getName software;
        softwareVersions = builtins.listToAttrs (
          map (pkg: {
            name = lib.getName pkg;
            value = lib.getVersion pkg;
          }) software
        );
      }
    )
  );
  files = pkgs.linkFarm "agent-files" (
    map (s: {
      name = "share/agentcluster/skills/${s.name}";
      path = s.source;
    }) skills
    ++ lib.optional (engine.instructions != null) {
      name = "share/agentcluster/AGENTS.md";
      path = engine.instructions;
    }
  );
in
assert lib.assertMsg (spec.resources.cpu > 0) "CPU limit must be positive";
assert lib.assertMsg (
  lib.all validEnv envKeys && lib.unique envKeys == envKeys
) "Invalid, duplicate or reserved environment variable";
assert lib.assertMsg (
  lib.unique skillNames == skillNames
  && lib.all (s: builtins.pathExists (s.source + "/SKILL.md")) skills
) "Each skill needs a unique name and SKILL.md";
pkgs.symlinkJoin {
  name = "${metadata.name}-${metadata.version}";
  paths = [
    manifest
    files
    engine.package
  ]
  ++ software;
  passthru = {
    inherit manifest;
    runtimeDefaults = {
      inherit (spec)
        llm
        network
        filesystem
        environment
        secrets
        databases
        instancePolicy
        resources
        ;
    };
  };
}
