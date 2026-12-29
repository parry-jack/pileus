"""Checks that the pull request title in the variable TITLE is a conventional commit."""

import os
import re
import sys

KINDS = {
    "feat": "a new feature",
    "fix": "a bug fix that affects users",
    "perf": "better performance",
    "docs": "documentation",
    "refactor": "code changes without an effect on behavior",
    "test": "tests",
    "build": "dependencies and packages",
    "ci": "workflows and their scripts",
    "chore": "other changes that don't affect users",
    "revert": "undoes an earlier change",
}
TITLE = re.compile(rf"(?P<kind>{'|'.join(KINDS)})(?P<scope>\([a-z0-9][a-z0-9 ,-]*\))?(?P<breaking>!)?: (?P<text>\S.*)")


def breaks(title: str) -> bool:
    """Whether a title marks a breaking change."""
    match = TITLE.fullmatch(title)
    return bool(match and match["breaking"])


def main() -> None:
    title = os.environ["TITLE"]
    if TITLE.fullmatch(title) is None:
        kinds = "\n".join(f"  {kind}: {meaning}" for kind, meaning in KINDS.items())
        sys.exit(
            f"{title!r} is not a conventional commit. Examples: `fix: keep a rate limit after a refresh`, or\n"
            f"`feat(python)!: save sessions automatically` for a breaking change. Types:\n{kinds}"
        )
    print("The title is valid")


if __name__ == "__main__":
    main()
