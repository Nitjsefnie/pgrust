#!/usr/bin/env python3
"""Holds the `allow` list of .github/dependabot.yml to the packages the manifests take from a registry.

Dependabot reads every manifest again for each dependency its list allows, and without a list that is each of the workspace's
own crates too. A registry package left out of the list would never be updated.
"""
import re
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
# the proofs and the bench rigs have lock files of their own, which Dependabot is not pointed at
MANIFESTS = ("*Cargo.toml", ":!proofs", ":!**/bench/rig/**")


def registry_packages(manifest):
    """The packages a manifest takes from a registry, by their own names.

    >>> sorted(registry_packages(tomllib.loads('''
    ... [dependencies]
    ... libc = "0.2"
    ... mcx = { path = "../mcx" }
    ... elog = { workspace = true }
    ... [target."cfg(unix)".dev-dependencies]
    ... renamed = { package = "loom", version = "0.7" }
    ... ''')))
    ['libc', 'loom']
    """
    names = set()
    for table in [manifest, *manifest.get("target", {}).values()]:
        for kind in ("dependencies", "dev-dependencies", "build-dependencies"):
            for name, how in table.get(kind, {}).items():
                how = {} if isinstance(how, str) else how
                if not how.keys() & {"path", "workspace"}:
                    names.add(how.get("package", name))
    return names


def main():
    files = subprocess.run(["git", "-C", str(ROOT), "ls-files", *MANIFESTS], check=True, capture_output=True, text=True).stdout.split()
    taken = set().union(*(registry_packages(tomllib.loads((ROOT / f).read_text())) for f in files))
    # a package whose registry source [patch] replaces is no update of Dependabot's
    taken -= set(tomllib.loads((ROOT / "Cargo.toml").read_text())["patch"]["crates-io"])
    listed = set(re.findall(r"^ +- dependency-name: (\S+)$", (ROOT / ".github/dependabot.yml").read_text(), re.M))
    for name in sorted(taken - listed):
        print(f".github/dependabot.yml: allow {name}, which a manifest takes from the registry")
    for name in sorted(listed - taken):
        print(f".github/dependabot.yml: {name} is allowed and no manifest takes it from the registry")
    return taken != listed


if __name__ == "__main__":
    sys.exit(main())
