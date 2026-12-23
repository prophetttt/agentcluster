{ pkgs, ... }:
{
  schemaVersion = 1;
  network = { ports = [ ]; };
  metadata = {
    name = "codex";
    version = "1.0.0";
  };
  engine = {
    type = "codex";
    package = pkgs.codex;
    executable = "codex";
  };
}
