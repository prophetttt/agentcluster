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
