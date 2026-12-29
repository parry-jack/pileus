"""Creates two badges, a page and a summary from the output of ci/coverage.sh: `python3 ci/report.py DIR`."""

import json
import re
import sys
import xml.etree.ElementTree as ET
from pathlib import Path
from typing import NamedTuple

ROOT = Path(__file__).resolve().parent.parent


class Lines(NamedTuple):
    """The number of executable lines in a file, and how many the tests ran."""

    file: str
    covered: int
    all: int

    @property
    def percent(self) -> int:
        """Rounded down, so that 100 means complete coverage."""
        return self.covered * 100 // self.all if self.all else 100


def rust_tests(text: str) -> tuple[int, int]:
    """The number of passed and failed tests in the output of `cargo test`."""
    results = re.findall(r"^test result: \w+\. (\d+) passed; (\d+) failed", text, re.MULTILINE)
    return sum(int(passed) for passed, _ in results), sum(int(failed) for _, failed in results)


def python_tests(text: str) -> tuple[int, int]:
    """The number of passed and failed tests in pytest's report."""
    passed = failed = 0
    for suite in ET.fromstring(text).iter("testsuite"):
        bad = int(suite.get("failures", 0)) + int(suite.get("errors", 0))
        failed += bad
        passed += int(suite.get("tests", 0)) - bad - int(suite.get("skipped", 0))
    return passed, failed


def rust_lines(report: dict) -> list[Lines]:
    files = report["data"][0]["files"]
    found = [(Path(file["filename"]), file["summary"]["lines"]) for file in files]
    return sorted(Lines(path.relative_to(ROOT).as_posix(), lines["covered"], lines["count"]) for path, lines in found)


def python_lines(report: dict) -> list[Lines]:
    files = report["files"].items()
    found = [(re.sub(r"^.*?(?=pileus/)", "", Path(name).as_posix()), file["summary"]) for name, file in files]
    return sorted(
        Lines(f"bindings/python/python/{name}", lines["covered_lines"], lines["num_statements"])
        for name, lines in found
    )


def total(name: str, lines: list[Lines]) -> Lines:
    return Lines(name, sum(line.covered for line in lines), sum(line.all for line in lines))


def badge(label: str, value: str, color: str) -> str:
    """An SVG badge. The widths are estimates, and `textLength` fits the text."""
    left, right = 7 * len(label) + 10, 7 * len(value) + 10
    width = left + right
    texts = "".join(
        f'<text x="{x}" y="14" textLength="{room - 10}">{text}</text>'
        for x, room, text in ((left / 2, left, label), (left + right / 2, right, value))
    )
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="20" role="img" aria-label="{label}: {value}">'
        f"<title>{label}: {value}</title>"
        f'<clipPath id="r"><rect width="{width}" height="20" rx="3"/></clipPath>'
        f'<g clip-path="url(#r)"><rect width="{left}" height="20" fill="#444d56"/>'
        f'<rect x="{left}" width="{right}" height="20" fill="{color}"/></g>'
        f'<g fill="#fff" text-anchor="middle" font-family="Verdana,Geneva,DejaVu Sans,sans-serif" font-size="11">{texts}</g>'
        "</svg>\n"
    )


def table(heading: str, lines: list[Lines]) -> str:
    rows = "\n".join(f"| `{line.file}` | {line.covered} of {line.all} | {line.percent} % |" for line in lines)
    return f"## {heading}\n\n| File | Lines | Covered |\n| --- | ---: | ---: |\n{rows}\n"


def main() -> None:
    folder = Path(sys.argv[1])

    def read(name: str) -> str:
        return (folder / name).read_text(encoding="utf-8")

    tests = {"Rust": rust_tests(read("rust-tests.txt")), "Python": python_tests(read("python-tests.xml"))}
    rust, python = (
        rust_lines(json.loads(read("rust-coverage.json"))),
        python_lines(json.loads(read("python-coverage.json"))),
    )
    passed, failed = (sum(numbers) for numbers in zip(*tests.values(), strict=True))
    if not all(done for done, _ in tests.values()) or not rust or not python:
        sys.exit("A report is empty")
    parts = [total("Rust", rust), total("Python", python)]
    whole = total("All", parts)

    color = "#2a7d3f" if whole.percent >= 90 else "#8f6a00" if whole.percent >= 75 else "#b3261e"
    (folder / "coverage.svg").write_text(badge("coverage", f"{whole.percent}%", color), encoding="utf-8")
    words, color = (f"{failed} failed", "#b3261e") if failed else (f"{passed} passed", "#2a7d3f")
    (folder / "tests.svg").write_text(badge("tests", words, color), encoding="utf-8")

    rows = "\n".join(
        f"| {part.file} | {tests[part.file][0]} passed | {part.covered} of {part.all} lines | {part.percent} % |"
        for part in parts
    )
    summary = (
        f"| | Tests | Covered | |\n| --- | ---: | ---: | ---: |\n{rows}\n"
        f"| **All** | **{passed} passed** | **{whole.covered} of {whole.all} lines** | **{whole.percent} %** |\n"
    )
    (folder / "summary.md").write_text(summary, encoding="utf-8")
    page = f"{summary}\n{table('Rust', rust)}\n{table('Python', python)}"
    (folder / "page.md").write_text(page, encoding="utf-8")
    print(summary)


if __name__ == "__main__":
    main()
