# Security Policy

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities.

Instead, report suspected vulnerabilities privately via GitHub Security
Advisories on this repository:
https://github.com/prophetttt/agentcluster/security/advisories/new

Include reproduction steps, affected component (control plane, model gateway,
Nix modules, or container runtime), and potential impact.

## Security Model Notes

- Current container isolation uses NixOS shared-kernel containers
  (`nixos-container`). It is not designed to provide VM-level isolation against
  untrusted kernel exploits.
- Files packaged into an Agent Nix bundle enter `/nix/store` and must be treated
  as public. Secrets must only be declared by reference and stored in SQLite or
  runtime environment variables.
- Bind the control plane (`--host 127.0.0.1`) and restrict `MODEL_GATEWAY_HOST`
  to the container bridge or firewall it appropriately in production.
- In `runtime` LLM mode, the container connects directly to the user-supplied
  `apiUrl`, so host firewall rules on `br-agent` must block egress to host
  management ports, link-local metadata (`169.254.169.254`), and private
  internal subnets. `/opt/agentcluster.env` is currently readable by UID 1000
  inside the container (even though Codex excludes the key from tool sub-shells),
  and `api_key` values are stored in the node-local SQLite `llm_credentials`
  table.
- In `builtin` LLM mode, personal account sessions (such as ChatGPT or AGY
  OAuth credentials) live inside `/home/agent`. Only attach sensitive workspaces
  and personal accounts to audited, trusted blueprints. See
  [ADR 0013](docs/adr/0013-llm-modes-and-security-boundaries.md) for the full
  comparison and hardening roadmap.
