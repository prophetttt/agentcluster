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
- Treat Nix inputs, tool arguments, package manifests and visible workspace data as public to the Run. Do not include raw credentials.
- Keep the management port on loopback behind an authenticated tunnel. A node token controls all tenants. A stdio token grants Shell access to one Run. Protect both from models and logs.
- Containers of the same tenant share a network namespace. Restrict egress to management endpoints, private services and cloud metadata. Keep authenticated browsers and debug ports outside the guest network.
- The external credential broker enforces grant scope, origin and one-time use. Never mount browser profiles or key files into a tool container.
- Back up old databases and restrict access to retired deployment directories. Upgrading does not erase credentials in previous databases, backups or signing-key files.
