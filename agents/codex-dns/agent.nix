{ pkgs, ... }:
{
  schemaVersion = 1;
  network = {
    ports = [ ];
    dns = [
      "1.1.1.1"
      "1.0.0.1"
    ];
  };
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
