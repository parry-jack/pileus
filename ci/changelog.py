"""Prints a version's section of CHANGELOG.md: `python3 ci/changelog.py v0.2.0`."""

import re
import sys
from pathlib import Path

CHANGELOG = Path(__file__).resolve().parent.parent / "CHANGELOG.md"


def part(text: str, version: str) -> str | None:
    """The section of a version, without its heading."""
    heading = re.compile(rf"^## {re.escape(version)}(?: .*)?$", re.MULTILINE)
    if (start := heading.search(text)) is None:
        return None
    rest = text[start.end() :]
    end = re.search(r"^## ", rest, re.MULTILINE)
    return rest[: end.start() if end else None].strip()


def main() -> None:
    version = sys.argv[1].removeprefix("v")
    found = part(CHANGELOG.read_text(encoding="utf-8"), version)
    if not found:
        sys.exit(f"{CHANGELOG.name} has no section for {version}")
    print(found)


if __name__ == "__main__":
    main()
