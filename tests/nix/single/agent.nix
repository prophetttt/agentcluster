{ pkgs, ... }:
{
  schemaVersion = 1;
  metadata = {
    name = "test-single-agent";
    version = "1.0.0";
  };
  engine = {
    type = "test";
    package = pkgs.hello;
    executable = "hello";
  };
  filesystem.home.persistent = false;
  filesystem.workspace.persistent = false;
}
