# Legacy static deployment: each Agent is declared here.
# Web-managed instances and bootstrap-only installation are not implemented yet.
# See ../docs/legacy-nixos-deployment.md.
# Import alongside inputs.agentcluster.nixosModules.default in your host flake.
{
  services.agentcluster = {
    enable = true;
    externalInterface = "ens3"; # Replace with your host's uplink.
    agents = {
      agent-1 = { hostAddress = "10.231.1.1"; address = "10.231.1.2"; };
      agent-2 = { hostAddress = "10.231.2.1"; address = "10.231.2.2"; };
      # Add environmentFile = "/etc/agentcluster/agent-1.env" for real LLM access.
    };
  };
}
