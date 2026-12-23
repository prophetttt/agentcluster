# Host-side adapter for a reviewed bundle. Only the host supplies real paths.
{
  bundle,
  stateVersion,
  networkNamespace ? null,
  homePath ? null,
  workspacePath ? null,
  grants ? { },
  settings ? bundle.runtimeDefaults,
}:
let
  inherit (settings) filesystem network;
  volume =
    target: hostPath:
    assert builtins.isString hostPath && builtins.substring 0 1 hostPath == "/";
    {
      name = target;
      value = {
        inherit hostPath;
        isReadOnly = false;
      };
    };
  mount =
    m:
    let
      grant = grants.${m.sourceRef} or (throw "Missing directory grant: ${m.sourceRef}");
    in
    assert
      builtins.match "/mnt/([a-zA-Z0-9_-][a-zA-Z0-9._-]*/)*[a-zA-Z0-9_-][a-zA-Z0-9._-]*" m.target != null;
    assert builtins.elem m.mode [
      "ro"
      "rw"
    ];
    assert m.mode == "ro" || (grant.writable or false);
    {
      name = m.target;
      value = {
        hostPath = grant.path;
        isReadOnly = m.mode == "ro";
      };
    };
  mounts =
    (if filesystem.home.persistent then [ (volume "/home/agent" homePath) ] else [ ])
    ++ (if filesystem.workspace.persistent then [ (volume "/workspace" workspacePath) ] else [ ])
    ++ map mount filesystem.mounts;
in
assert builtins.elem network.mode [
  "host"
  "bridge"
  "none"
];
assert network.mode != "bridge" || (
  networkNamespace != null && builtins.match "/run/netns/[a-zA-Z0-9_-]+" networkNamespace != null
);
assert network.internet == (network.mode != "none");
assert network.ports == bundle.runtimeDefaults.network.ports;
assert filesystem.workspace.path == "/workspace";
assert builtins.length mounts == builtins.length (builtins.attrNames (builtins.listToAttrs mounts));
{
  autoStart = false;
  privateNetwork = network.mode == "none";
  networkNamespace = if network.mode == "bridge" then networkNamespace else null;
  bindMounts = builtins.listToAttrs mounts;
  config =
    { ... }:
    {
      system.stateVersion = stateVersion;
      users.groups.agent = { };
      users.users.agent = {
        isNormalUser = true;
        group = "agent";
        home = "/home/agent";
      };
      environment.systemPackages = [ bundle ];
      environment.etc."agentcluster/manifest.json".source = "${bundle}/share/agentcluster/manifest.json";
      environment.etc."agentcluster/settings.json".text = builtins.toJSON settings;
      networking.nameservers = network.dns;
      networking.useDHCP = false;
      networking.firewall.enable = false;
      systemd.tmpfiles.rules = [ "d /workspace 0700 agent agent -" ];
    };
}
