"""Updates the version and the changelog for the next release, based on commit titles since the last one.

git-cliff (cliff.toml) determines both. Text under "Unreleased" in the changelog is placed first in the new section.
"""

import datetime
import re
import subprocess

import version
from changelog import CHANGELOG, part

UNRELEASED = "## Unreleased"


def cliff(*arguments: str) -> str:
    command = ["git-cliff", "--config", "cliff.toml", *arguments]
    return subprocess.run(command, cwd=version.ROOT, check=True, text=True, stdout=subprocess.PIPE).stdout.strip()


def released(text: str, number: str, day: datetime.date, changes: str) -> str:
    """The changelog with the unreleased changes moved to a new version."""
    by_hand = part(text, "Unreleased") or ""
    body = "\n\n".join(words for words in (by_hand, changes) if words)
    whole = re.compile(rf"^{UNRELEASED}$.*?(?=^## |\Z)", re.MULTILINE | re.DOTALL)
    text, changed = whole.subn(lambda _: f"{UNRELEASED}\n\n## {number} - {day}\n\n{body}\n\n", text, count=1)
    assert changed == 1
    return text.rstrip() + "\n"


def main() -> None:
    now = version.current()
    tags = subprocess.run(
        ["git", "tag", "--list", "v*"], cwd=version.ROOT, check=True, text=True, stdout=subprocess.PIPE
    )
    # The first release uses the current version.
    number = cliff("--bumped-version").removeprefix("v") if tags.stdout.strip() else now
    text = CHANGELOG.read_text(encoding="utf-8")
    if part(text, number) is not None:
        print(f"The changelog already has {number}")
        return
    changes = cliff("--unreleased", "--strip", "all")
    if tags.stdout.strip() and not changes:
        print("No changes that affect users")
        return
    today = datetime.datetime.now(datetime.UTC).date()
    CHANGELOG.write_text(released(text, number, today, changes), encoding="utf-8")
    version.write(number)
    print(f"{now} → {number}")


if __name__ == "__main__":
    main()
