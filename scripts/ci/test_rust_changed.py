"""More doctests."""
import os
import subprocess
import tempfile
from pathlib import Path
from unittest import mock

import rust_changed

MANIFEST = '[package]\nname = "p"\nversion = "0.0.2"\n[lib]\npath = "p.rs"\n'
STALE = 'version = 4\n\n[[package]]\nname = "p"\nversion = "0.0.1"\n'


def commit_with_stale_lock():
    """
    >>> commit_with_stale_lock()
    the manifests put lock files out of step; mended in the work tree, for this commit: git add p/Cargo.lock
    [1, 0]
    """
    clean = {name: value for name, value in os.environ.items() if not name.startswith("GIT_")}
    with tempfile.TemporaryDirectory() as folder, mock.patch.dict(os.environ, clean, clear=True), \
            mock.patch.object(rust_changed, "ROOT", Path(folder)):
        crate = Path(folder, "p")
        crate.mkdir()
        for name, text in {"Cargo.toml": MANIFEST, "p.rs": "", "Cargo.lock": STALE}.items():
            (crate / name).write_text(text, encoding="utf-8")
        subprocess.run(["git", "init", "-q", folder], check=True)
        rust_changed.git("add", ".")
        refused = rust_changed.pre_commit()
        assert 'version = "0.0.2"' in (crate / "Cargo.lock").read_text(encoding="utf-8")
        rust_changed.git("add", "p/Cargo.lock")
        return [refused, rust_changed.pre_commit()]
