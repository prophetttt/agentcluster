{ pkgs, ... }:
{
  schemaVersion = 1;
  metadata = { name = "runtime-smoke-agent"; version = "1.0.0"; };
  engine = { type = "test"; package = pkgs.hello; executable = "hello"; };
}
