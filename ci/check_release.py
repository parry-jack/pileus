"""Checks that the pushed tag is a valid release."""

import json
import os
import subprocess
import sys
from typing import Any

import version
from changelog import CHANGELOG, part


def api(path: str) -> Any:
    return json.loads(subprocess.run(["gh", "api", path], check=True, stdout=subprocess.PIPE).stdout)


def main() -> None:
    repository, tag, commit = (os.environ[f"GITHUB_{name}"] for name in ("REPOSITORY", "REF_NAME", "SHA"))
    if tag != f"v{version.current()}":
        sys.exit(f"The tag is {tag}, but the version in Cargo.toml is {version.current()}")
    if api(f"repos/{repository}")["visibility"] != "public":
        sys.exit("Releases from a private repository are disabled")
    if part(CHANGELOG.read_text(encoding="utf-8"), version.current()) is None:
        sys.exit(f"{tag} is not in the changelog")

    pointed = api(f"repos/{repository}/git/ref/tags/{tag}")["object"]
    if pointed["type"] != "tag":
        sys.exit("The tag is not signed. Create it with `git tag --sign`")
    signed = api(f"repos/{repository}/git/tags/{pointed['sha']}")
    if not signed["verification"]["verified"]:
        sys.exit(f"GitHub can't verify the tag's signature: {signed['verification']['reason']}")
    if signed["object"]["sha"] != commit:
        sys.exit("The tag does not point to the checked-out commit")

    if subprocess.run(["git", "merge-base", "--is-ancestor", commit, "origin/main"], check=False).returncode:
        sys.exit("The commit is not on main")
    runs = api(f"repos/{repository}/actions/workflows/ci.yml/runs?head_sha={commit}&event=push&branch=main")[
        "workflow_runs"
    ]
    if not any(run["conclusion"] == "success" for run in runs):
        sys.exit("CI has not passed for this commit on main")
    print(f"{tag} is a valid release")


if __name__ == "__main__":
    main()
