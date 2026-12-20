{ pkgs, runtime, nixpkgsRev ? null }:
{ name, version, systemPrompt, skills ? [], software ? [] }:
assert pkgs.lib.assertMsg (builtins.match "[a-zA-Z0-9][a-zA-Z0-9_-]*" name != null) "Agent name must be a valid executable name";
let
  manifest = pkgs.writeTextDir "share/agentcluster/manifest.json" (builtins.toJSON {
    schemaVersion = 1;
    inherit name version systemPrompt;
    skills = map (skill: { inherit (skill) name; instructions = builtins.readFile skill.path; }) skills;
    software = map (pkg: pkgs.lib.getName pkg) software;
    softwareVersions = builtins.listToAttrs (map (pkg: {
      name = pkgs.lib.getName pkg;
      value = pkgs.lib.getVersion pkg;
    }) software);
    inherit nixpkgsRev;
  });
in pkgs.symlinkJoin {
  name = "${name}-${version}";
  paths = [ manifest ] ++ software;
  nativeBuildInputs = [ pkgs.makeWrapper ];
  postBuild = ''
    mkdir -p $out/bin
    makeWrapper ${runtime}/bin/agentcluster $out/bin/${name} \
      --set AGENT_PROFILE ${manifest}/share/agentcluster/manifest.json \
      ${pkgs.lib.optionalString (software != []) "--prefix PATH : ${pkgs.lib.escapeShellArg (pkgs.lib.makeBinPath software)}"} \
      --add-flags worker
  '';
  passthru = { inherit manifest; };
}
