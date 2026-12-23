{ pkgs, ... }:
{
  schemaVersion = 1;
  network = { ports = [ { name = "web"; default = 8080; environment = "PORT"; editable = true; protocol = "tcp"; } ]; };
  metadata = { name = "runtime-smoke-agent"; version = "1.0.0"; };
  engine = { type = "test"; package = pkgs.hello; executable = "hello"; };
}
