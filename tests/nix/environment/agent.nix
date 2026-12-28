{ pkgs, ... }:
{
  schemaVersion = 2;
  metadata = { name = "environment-smoke"; version = "1"; };
  software = [ pkgs.jq ];
  # Deterministic stdio fixture for JSON-RPC framing, not a full MCP server.
  stdioMcp = [
    {
      name = "probe";
      package = pkgs.jq;
      executable = "jq";
      args = [ "--unbuffered" "-c" "select(.method == \"tools/list\") | {jsonrpc, id, result: {tools: []}}" ];
    }
  ];
}
