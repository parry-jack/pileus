"""Prints the CI jobs that a change can affect: `python3 ci/changes.py [BASE]`.

Compares HEAD with the commit BASE. Without BASE, prints all jobs.
"""

import ast
import subprocess
import sys
from fnmatch import fnmatchcase

# They take a few seconds and also check for new vulnerabilities, so they always run.
ALWAYS = {"workflows", "dependencies"}
# `coverage` runs all tests once, on Linux. `rust` and `python` repeat them on macOS, Windows and other Python versions,
# which is most of the cost.
ALL = ALWAYS | {"style", "coverage", "rust", "python", "packages", "semver", "site"}
# What comments and docstrings can affect: the reference, and the examples in it.
WORDS = {"style", "coverage", "site"}

# The first pattern that matches a file counts, and `*` also matches `/`. A file that matches none affects all jobs, so
# list only files that certainly don't affect the jobs left out.
AFFECTED: list[tuple[str, set[str]]] = [
    # The tests run the examples and check the links.
    ("docs/*", {"coverage", "site"}),
    ("README.md", {"coverage"}),
    ("DESIGN.md", {"coverage"}),
    ("*/README.md", {"coverage", "packages"}),
    ("CHANGELOG.md", {"site"}),
    ("SECURITY.md", {"site"}),
    ("zensical.toml", {"site"}),
    ("CODE_OF_CONDUCT.md", set()),
    ("CONTRIBUTING.md", set()),
    ("RELEASING.md", set()),
    ("THIRD_PARTY.md", {"packages"}),
    ("COPYING*", {"packages"}),
    ("licenses/*", {"packages"}),
    ("about.*", {"packages"}),
    ("cliff.toml", set()),
    ("deny.toml", set()),
    ("rustfmt.toml", {"style"}),
    (".gitignore", set()),
    ("bindings/python/python/*", ALL - {"rust"}),
    # Runs the examples in the documentation.
    ("bindings/python/tests/test_readme.py", {"style", "coverage"}),
    ("bindings/python/tests/*", {"style", "coverage", "python"}),
    ("crates/pileus/tests/*", {"style", "coverage", "rust"}),
    ("crates/pileus/examples/*", {"style", "coverage", "rust", "packages", "site"}),
    ("crates/fake-icloud/src/*", {"style", "coverage", "rust", "python"}),
    ("crates/fake-icloud/tests/*", {"style", "coverage", "rust"}),
    (".github/workflows/ci.yml", ALL),
    (".github/*", {"style"}),
    ("ci/changes.py", ALL),
    ("ci/tool.py", ALL),
    ("ci/tools.txt", ALL),
    ("ci/coverage.sh", {"coverage", "site"}),
    ("ci/report.py", {"style", "coverage", "site"}),
    ("ci/pages.py", {"style", "site"}),
    ("ci/site.sh", {"site"}),
    ("ci/build.sh", {"packages"}),
    ("ci/packages.py", {"style", "packages"}),
    ("ci/test-wheel.sh", {"packages"}),
    ("ci/semver.sh", {"semver"}),
    ("ci/title.py", {"style", "semver"}),
    ("ci/*.py", {"style"}),
    ("ci/*.sh", set()),
    ("ci/actions.txt", {"style"}),
]


def code(file: str, text: str) -> object:
    """The content of a source file without comments and docstrings."""
    if file.endswith(".rs"):
        lines = [line.strip() for line in text.splitlines()]
        return [line for line in lines if line and not line.startswith("//")]
    tree = ast.parse(text)
    for node in ast.walk(tree):
        if isinstance(body := getattr(node, "body", None), list):
            node.body = [
                part for part in body if not (isinstance(part, ast.Expr) and isinstance(part.value, ast.Constant))
            ]
    return ast.dump(tree)


def same_code(file: str, old: str | None, new: str | None) -> bool:
    """Whether only comments or docstrings of a file have changed. None means that the file doesn't exist."""
    if old is None or new is None or not file.endswith((".rs", ".py", ".pyi")):
        return False
    try:
        return code(file, old) == code(file, new)
    except SyntaxError:
        return False


def affected(file: str) -> set[str]:
    return next((jobs for pattern, jobs in AFFECTED if fnmatchcase(file, pattern)), ALL)


def git(*arguments: str) -> str:
    return subprocess.run(["git", *arguments], check=True, stdout=subprocess.PIPE, encoding="utf-8").stdout


def content(commit: str, file: str) -> str | None:
    exists = git("ls-tree", "--name-only", commit, "--", file)
    return git("show", f"{commit}:{file}") if exists else None


def main() -> None:
    selected = set(ALWAYS)
    if len(sys.argv) > 1:
        base = sys.argv[1]
        for file in git("diff", "--name-only", "--no-renames", "-z", base, "HEAD").split("\0")[:-1]:
            jobs = affected(file)
            if same_code(file, content(base, file), content("HEAD", file)):
                jobs = jobs & WORDS
            print(f"{file}: {', '.join(sorted(jobs)) or 'none'}", file=sys.stderr)
            selected |= jobs
    else:
        selected = ALL
    # Commas at both ends, so that a workflow can look for `,site,`.
    print(f"jobs=,{','.join(sorted(selected))},")


if __name__ == "__main__":
    main()
