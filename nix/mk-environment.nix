# Version 2 has no harness, auth material, instructions, skills or HTTP endpoints.
{ pkgs, nixpkgsRev ? null }:
definition:
let
  inherit (pkgs) lib;
  allowed = lib.splitString "\n" (lib.removeSuffix "\n" (builtins.readFile ./allowed-packages.txt));
  approved = pkg: lib.isDerivation pkg && lib.any (name: pkgs.${name}.outPath == pkg.outPath) allowed;
  software = definition.software or [ ];
  tools = definition.stdioMcp or [ ];
  names = map (tool: tool.name) tools;
  id = s: builtins.match "[a-zA-Z0-9_][a-zA-Z0-9._-]*" s != null;
  validTool = tool:
    lib.subtractLists [ "name" "package" "executable" "args" ] (builtins.attrNames tool) == [ ]
    && id tool.name && tool.name != "shell" && id tool.executable
    && approved tool.package && lib.all builtins.isString (tool.args or [ ]);
  manifest = pkgs.writeTextDir "share/agentcluster/manifest.json" (builtins.toJSON {
    inherit (definition) schemaVersion metadata;
    inherit nixpkgsRev;
    software = map lib.getName software;
    softwareVersions = builtins.listToAttrs (map (pkg: {
      name = lib.getName pkg;
      value = lib.getVersion pkg;
    }) software);
    stdioMcp = map (tool: tool // { package = lib.getName tool.package; }) tools;
  });
  # Pin each executable to its own package, not a PATH lookup in writable storage.
  binaries = pkgs.linkFarm "stdio-mcp" (map (tool: {
    name = "bin/ac-mcp-${tool.name}";
    path = "${tool.package}/bin/${tool.executable}";
  }) tools);
in
assert definition.schemaVersion == 2;
assert lib.subtractLists [ "schemaVersion" "metadata" "software" "stdioMcp" "network" ] (builtins.attrNames definition) == [ ];
assert lib.subtractLists [ "name" "version" "displayName" "description" "author" ] (builtins.attrNames definition.metadata) == [ ];
assert lib.subtractLists [ "dns" ] (builtins.attrNames (definition.network or { })) == [ ];
assert lib.all validTool tools && lib.unique names == names;
assert lib.all approved software;
pkgs.symlinkJoin {
  name = "environment-${definition.metadata.name}-${definition.metadata.version}";
  paths = [ manifest binaries ] ++ software;
  passthru = { inherit manifest; };
}
