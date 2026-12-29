"""Reads and writes the version in Cargo.toml and Cargo.lock."""

import re
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LINE = re.compile(r'(?m)^version = "[^"]+"$')


def current() -> str:
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    assert isinstance(version, str)
    return version


def members() -> list[str]:
    """The names of all workspace crates, which share the version."""
    paths = [*ROOT.glob("crates/*/Cargo.toml"), ROOT / "bindings/python/Cargo.toml"]
    return sorted(tomllib.loads(path.read_text(encoding="utf-8"))["package"]["name"] for path in paths)


def change(manifest: str, lock: str, names: list[str], version: str) -> tuple[str, str]:
    """Cargo.toml and Cargo.lock with a new version."""
    manifest, changed = LINE.subn(f'version = "{version}"', manifest, count=1)
    assert changed == 1
    for name in names:
        ours = re.compile(rf'(?m)^(name = "{re.escape(name)}"\nversion = )"[^"]+"$')
        lock, changed = ours.subn(rf'\g<1>"{version}"', lock)
        assert changed == 1, name
    return manifest, lock


def write(version: str) -> None:
    manifest, lock = ROOT / "Cargo.toml", ROOT / "Cargo.lock"
    texts = change(manifest.read_text(encoding="utf-8"), lock.read_text(encoding="utf-8"), members(), version)
    manifest.write_text(texts[0], encoding="utf-8")
    lock.write_text(texts[1], encoding="utf-8")
