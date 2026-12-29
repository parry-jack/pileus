"""Checks that workflows only use the actions in actions.txt, pinned by commit.

`python3 ci/actions.py` checks the workflows offline. `python3 ci/actions.py --fetch` also checks that each action's
release tag still points to the listed commit, and that its files match the listed sha256.
"""

import hashlib
import re
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import NamedTuple

ROOT = Path(__file__).resolve().parent.parent
USES = re.compile(r"^\s*(?:-\s+)?uses:\s*(?P<what>\S+)(?:\s+#\s*(?P<version>\S+))?\s*$")


class Action(NamedTuple):
    name: str
    version: str
    commit: str
    digest: str
    checked: str


def listed() -> dict[str, Action]:
    lines = (ROOT / "ci/actions.txt").read_text(encoding="utf-8").splitlines()
    actions = [Action(*line.split()) for line in lines if line and not line.startswith("#")]
    return {action.name: action for action in actions}


def problems(text: str, allowed: dict[str, Action]) -> list[str]:
    """The violations in one workflow."""
    found = []
    for number, line in enumerate(text.splitlines(), 1):
        if not re.match(r"^\s*(?:-\s+)?[\"']?uses[\"']?\s*:", line):
            continue
        match = USES.match(line)
        name, _, commit = (match["what"] if match else "").partition("@")
        action = allowed.get(name)
        if not match or not action:
            found.append(f"line {number}: `{line.strip()}` is not in ci/actions.txt")
        elif commit != action.commit or match["version"] != action.version:
            found.append(f"line {number}: {name} must be `{name}@{action.commit} # {action.version}`")
    return found


def git(*arguments: str, folder: str | None = None) -> bytes:
    return subprocess.run(["git", *arguments], cwd=folder, check=True, stdout=subprocess.PIPE).stdout


def digest(folder: str) -> str:
    """One sha256 for all files of a checkout: the hash of their hashes, sorted by name."""
    names = sorted(name for name in git("ls-files", "-z", folder=folder).split(b"\0") if name)
    whole = hashlib.sha256()
    for name in names:
        content = (Path(folder) / name.decode()).read_bytes()
        whole.update(f"{hashlib.sha256(content).hexdigest()}  ".encode() + name + b"\n")
    return whole.hexdigest()


def fetched(action: Action) -> list[str]:
    """How an action on GitHub differs from the list."""
    address = f"https://github.com/{action.name}.git"
    tag = f"refs/tags/{action.version}"
    # For an annotated tag, `^{}` returns the commit instead of the tag object.
    refs = dict(
        reversed(line.split("\t")) for line in git("ls-remote", address, tag, f"{tag}^{{}}").decode().splitlines()
    )
    found = []
    if (commit := refs.get(f"{tag}^{{}}", refs.get(tag))) != action.commit:
        found.append(f"{action.name}: the tag {action.version} points to {commit}")
    with tempfile.TemporaryDirectory() as folder:
        git("init", "-q", folder=folder)
        git("-c", "core.autocrlf=false", "fetch", "-q", "--depth=1", address, action.commit, folder=folder)
        git("-c", "core.autocrlf=false", "checkout", "-q", "FETCH_HEAD", folder=folder)
        if (now := digest(folder)) != action.digest:
            found.append(f"{action.name}: its files have the sha256 {now}")
    return found


def main() -> None:
    allowed = listed()
    found = []
    for path in sorted((ROOT / ".github").rglob("*.y*ml")):
        text = path.read_text(encoding="utf-8")
        found += [f"{path.relative_to(ROOT)}, {problem}" for problem in problems(text, allowed)]
    if "--fetch" in sys.argv[1:]:
        for action in allowed.values():
            found += fetched(action)
    if found:
        sys.exit("\n".join(found))
    print("All actions match ci/actions.txt")


if __name__ == "__main__":
    main()
