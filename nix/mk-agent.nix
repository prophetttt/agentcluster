{
  pkgs,
  nixpkgsRev ? null,
}:
definition:
let
  inherit (pkgs) lib;
  # "default" is the author-facing port value. The runtime uses "container".
  normalize = p: if p ? default then
    assert !(p ? container);
    (builtins.removeAttrs p [ "default" ]) // { container = p.default; }
    else p;
  raw = builtins.removeAttrs definition [ "resources" ];
  normalized = raw // lib.optionalAttrs (raw ? network.ports) {
    network = raw.network // { ports = map normalize raw.network.ports; };
  };
  spec =
    (lib.evalModules {
      modules = [
        ./agent-module.nix
        { config = normalized; }
      ];
    }).config;
  inherit (spec)
    metadata
    engine
    skills
    software
    ;
  listenerNames = builtins.attrNames spec.listeners;
  listenerDefs = builtins.attrValues spec.listeners;
  portNames = map (p: p.name) (builtins.filter (p: p.name != null) spec.network.ports);
  listeners = map (p: "${p.protocol}/${toString p.container}") spec.network.ports;
  skillNames = map (s: s.name) skills;
  validEnv =
    key:
    builtins.match "[A-Za-z_][A-Za-z0-9_]*" key != null
    &&
      builtins.match "(AGENTCLUSTER_.*|CODEX_HOME|HOME|PATH|GATEWAY_TOKEN_FILE|AGENT_INSTANCE_ID|AGENT_RUN_ID)" key
      == null;
  envKeys =
    builtins.attrNames spec.environment
    ++ map (p: p.environment) (builtins.filter (p: p.environment != null) spec.network.ports)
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
        listeners = lib.mapAttrs (
          _: l:
          l
          // {
            package = lib.getName l.package;
            version = lib.getVersion l.package;
          }
        ) spec.listeners;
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
assert lib.assertMsg (
  (listeners == [ ] || spec.network.mode == "bridge")
  && lib.unique listeners == listeners
  && lib.unique portNames == portNames
  && lib.all (p: p.container > 0 && (!p.editable || (p.name != null && p.environment != null))) spec.network.ports
) "Agent listeners require bridge mode and unique nonzero protocol/port pairs";
assert lib.assertMsg (
  lib.all validEnv envKeys && lib.unique envKeys == envKeys
) "Invalid, duplicate or reserved environment variable";
assert lib.assertMsg (
  lib.unique skillNames == skillNames
  && lib.all (s: builtins.pathExists (s.source + "/SKILL.md")) skills
) "Each skill needs a unique name and SKILL.md";
assert lib.assertMsg (
  lib.all (k: builtins.match "[a-zA-Z0-9_-][a-zA-Z0-9._-]*" k != null) listenerNames
  && lib.all (
    l: l.events != [ ] && lib.unique l.events == l.events && l.restartSec >= 1 && l.restartSec <= 3600
  ) listenerDefs
) "Each listener needs a valid key, unique non-empty events, and restartSec in 1..3600";
pkgs.symlinkJoin {
  name = "${metadata.name}-${metadata.version}";
  paths = [
    manifest
    files
    engine.package
  ]
  ++ map (l: l.package) listenerDefs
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
        ;
    };
  };
}
