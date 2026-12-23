#!/usr/bin/env python3
"""Compare a project's AGENTS.md software requirements with a role manifest.

Recognized requirements live in one fenced `agentcluster-software-versions`
block with `package = version` entries. Other AGENTS.md prose is ignored.
"""

import argparse
import json
import re
import sys
from pathlib import Path


def requirements(text: str) -> dict[str, str]:
    blocks = re.findall(
        r"^```agentcluster-software-versions\s*\n(.*?)^```\s*$",
        text,
        flags=re.MULTILINE | re.DOTALL,
    )
    if len(blocks) > 1:
        raise ValueError("AGENTS.md has multiple software version blocks")
    result: dict[str, str] = {}
    if not blocks:
        return result
    for line_number, line in enumerate(blocks[0].splitlines(), 1):
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        match = re.fullmatch(r"\s*([A-Za-z0-9][A-Za-z0-9_+.-]*)\s*=\s*([^\s#]+)\s*", line)
        if not match:
            raise ValueError(f"invalid software version entry on line {line_number}: {line!r}")
        name, version = match.groups()
        if name in result:
            raise ValueError(f"duplicate software requirement: {name}")
        result[name] = version
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("agents_md", type=Path)
    args = parser.parse_args()
    try:
        manifest = json.loads(args.manifest.read_text())
        expected = requirements(args.agents_md.read_text())
        actual = manifest["softwareVersions"]
        if not isinstance(actual, dict):
            raise ValueError("manifest softwareVersions must be an object")
    except (OSError, ValueError, KeyError) as error:
        print(f"version check failed: {error}", file=sys.stderr)
        return 2
    conflicts = []
    for name, version in expected.items():
        resolved = actual.get(name)
        if resolved != version:
            conflicts.append(f"{name}: AGENTS.md requires {version}, role package has {resolved or 'none'}")
    if conflicts:
        print("software version mismatch:\n" + "\n".join(conflicts), file=sys.stderr)
        return 1
    print(f"software versions match ({len(expected)} requirements)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
