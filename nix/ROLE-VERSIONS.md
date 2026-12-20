# Role package software versions

The role manifest records the resolved Nix package version for each software dependency in `softwareVersions`, plus the locked nixpkgs revision in `nixpkgsRev`. It does not contain personal credentials. The `software` name list remains available to existing workers.

Projects may declare exact versions in their `AGENTS.md`.

```agentcluster-software-versions
curl = 8.0.0
jq = 1.7.1
```

Run `python3 nix/check-software-versions.py <role-manifest.json> <project-AGENTS.md>` before assigning a role to a project. The command reports every missing or mismatched package and returns a nonzero exit code. The versions above only illustrate the format. Copy the actual versions from the built role manifest. Text elsewhere in `AGENTS.md` is not treated as an install instruction.
