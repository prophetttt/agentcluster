{ pkgs, ... }:
{
  schemaVersion = 1;
  metadata = {
    name = "test-folder-agent";
    version = "1.0.0";
  };
  engine = {
    type = "test";
    package = pkgs.hello;
    executable = "hello";
    instructions = ./AGENTS.md;
  };
  skills = [
    {
      name = "review";
      source = ./skills/review;
    }
  ];
  software = [ pkgs.curl pkgs.jq ];
  network.mode = "bridge";
  filesystem.mounts = [
    {
      sourceRef = "source-code";
      target = "/mnt/source";
      mode = "ro";
    }
  ];
}
