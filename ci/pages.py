"""Generates documentation pages from other files: `python3 ci/pages.py [REPORT]`.

REPORT is the output folder of `ci/coverage.sh`, for the page about tests and the badges. `python3 ci/pages.py --check
SITE` checks that the built site loads nothing from other hosts.
"""

import re
import shutil
import sys
from html.parser import HTMLParser
from pathlib import Path

from report import badge

ROOT = Path(__file__).resolve().parent.parent
DOCS = ROOT / "docs"
SOURCE = re.search(r'^repo_url = "(.+)"$', (ROOT / "zensical.toml").read_text(encoding="utf-8"), re.MULTILINE)[1]


def with_full_links(text: str) -> str:
    """Turns relative links into links to the repository."""
    return re.sub(r"\]\((?!https?:|#|mailto:)([^)]+)\)", rf"]({SOURCE}/blob/main/\1)", text)


def make(report: Path | None) -> None:
    badges = DOCS / "badges"
    badges.mkdir(exist_ok=True)
    (badges / "licence.svg").write_text(badge("licence", "LGPL-3.0-or-later", "#2f5d8a"), encoding="utf-8")
    for page in ("CHANGELOG", "SECURITY"):
        text = with_full_links((ROOT / f"{page}.md").read_text(encoding="utf-8"))
        (DOCS / f"{page.lower()}.md").write_text(text, encoding="utf-8")

    tests = "# Tests and coverage\n\n"
    if report is None:
        tests += "This site was built without a test report.\n"
    else:
        for name in ("tests", "coverage"):
            shutil.copy(report / f"{name}.svg", badges)
        tests += (
            "Results of the latest commit on `main`. The tests run against [a simulated iCloud](testing.md), not Apple's "
            f"servers.\n\n{(report / 'page.md').read_text(encoding='utf-8')}"
        )
    (DOCS / "tests.md").write_text(tests, encoding="utf-8")


class Fetched(HTMLParser):
    """Collects the URLs that a browser loads with a page, as opposed to links."""

    def __init__(self) -> None:
        super().__init__()
        self.addresses: list[str] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        values = dict(attrs)
        if tag == "link" and values.get("rel") in {"canonical", "alternate", "next", "prev", "edit"}:
            return
        names = ("src", "srcset", "poster", "data") + (("href",) if tag == "link" else ())
        self.addresses += [values[name] or "" for name in names if name in values]


def fetched_from_elsewhere(site: Path) -> list[str]:
    found = []
    for page in sorted(site.rglob("*.html")):
        parser = Fetched()
        parser.feed(page.read_text(encoding="utf-8"))
        found += [f"{page.relative_to(site)}: {address}" for address in parser.addresses if "//" in address]
    for sheet in sorted(site.rglob("*.css")):
        addresses = re.findall(r"url\(\s*[\"']?((?:https?:)?//[^)\"']+)", sheet.read_text(encoding="utf-8"))
        found += [f"{sheet.relative_to(site)}: {address}" for address in addresses]
    return found


def main() -> None:
    if sys.argv[1:2] == ["--check"]:
        if found := fetched_from_elsewhere(Path(sys.argv[2])):
            sys.exit("The site loads files from other hosts:\n" + "\n".join(found))
        return
    make(Path(sys.argv[1]) if len(sys.argv) > 1 else None)


if __name__ == "__main__":
    main()
