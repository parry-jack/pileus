"""Tests for the CI scripts: `python3 -m unittest discover -s ci`."""

import datetime
import io
import re
import tarfile
import tempfile
import unittest
from fnmatch import fnmatchcase
from pathlib import Path
from typing import Any, ClassVar
from unittest import mock

import actions
import changelog
import changes
import next_release
import packages
import pages
import report
import settings
import title
import tool
import version

COMMIT, OTHER = "a" * 40, "b" * 40


class Actions(unittest.TestCase):
    allowed: ClassVar = {"actions/checkout": actions.Action("actions/checkout", "v7.0.1", COMMIT, "", "")}

    def wrong(self, line: str) -> bool:
        return bool(actions.problems(f"    steps:\n      {line}\n", self.allowed))

    def test_only_what_is_on_the_list(self) -> None:
        self.assertFalse(self.wrong(f"- uses: actions/checkout@{COMMIT} # v7.0.1"))
        self.assertFalse(self.wrong("- run: echo uses: nothing"))
        for line in (
            "- uses: actions/checkout@v7.0.1",
            f"- uses: actions/checkout@{COMMIT}",
            f"- uses: actions/checkout@{COMMIT} # v7",
            f"- uses: actions/checkout@{OTHER} # v7.0.1",
            f"- uses: somebody/checkout@{COMMIT} # v7.0.1",
            f"uses: 'actions/checkout@{COMMIT}' # v7.0.1",
            "- uses: docker://alpine",
            "- uses: ./.github/actions/ours",
            '- "uses": somebody/else@main',
            "- uses : somebody/else@main",
            "- uses:",
        ):
            self.assertTrue(self.wrong(line), line)

    def test_nothing_is_on_the_list_twice(self) -> None:
        lines = (actions.ROOT / "ci/actions.txt").read_text(encoding="utf-8").splitlines()
        self.assertEqual(len(actions.listed()), sum(bool(line) and not line.startswith("#") for line in lines))


class Changes(unittest.TestCase):
    workflow = (actions.ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")

    def test_the_workflow_knows_the_same_jobs(self) -> None:
        asked = re.findall(
            r"^  (\w+):\n(?:    .*\n)*?    if: .*contains\(needs\.changes\.outputs\.jobs, ',(\w+),'\)",
            self.workflow,
            re.MULTILINE,
        )
        self.assertEqual({job for job, _ in asked}, changes.ALL)
        self.assertTrue(all(job == name for job, name in asked))
        (needed,) = re.findall(r"^  passed:\n(?:    .*\n)*?    needs: \[(.+)\]", self.workflow, re.MULTILINE)
        self.assertEqual(set(needed.split(", ")), changes.ALL | {"changes"})

    def test_every_pattern_matches_a_file(self) -> None:
        files = changes.git("-C", str(actions.ROOT), "ls-files").splitlines()
        first = [
            next((pattern for pattern, _ in changes.AFFECTED if fnmatchcase(file, pattern)), None) for file in files
        ]
        self.assertEqual({pattern for pattern, _ in changes.AFFECTED} - set(first), set())

    def test_affected_jobs(self) -> None:
        for file in (
            "crates/pileus/src/client.rs",
            "bindings/python/src/run.rs",
            "Cargo.lock",
            "bindings/python/uv.lock",
            "new.txt",
        ):
            self.assertEqual(changes.affected(file), changes.ALL)
        self.assertEqual(changes.affected("docs/index.md"), {"coverage", "site"})
        self.assertNotIn("rust", changes.affected("bindings/python/python/pileus/_files.py"))
        self.assertIn("python", changes.affected("bindings/python/python/pileus/_files.py"))

    def test_comments_are_not_code(self) -> None:
        rust = "/// Old.\nfn a() {\n    b(); // c\n}\n"
        self.assertTrue(changes.same_code("a.rs", rust, "// New.\n\n" + rust.replace("Old", "New")))
        self.assertFalse(changes.same_code("a.rs", rust, rust.replace("b()", "c()")))
        python = 'class A:\n    """Old."""\n\n    b = 1\n    """Old."""\n'
        self.assertTrue(changes.same_code("a.py", python, "# New\n" + python.replace("Old", "New")))
        self.assertFalse(changes.same_code("a.py", python, python.replace("1", "2")))
        self.assertFalse(changes.same_code("a.py", python, "class A:"))
        self.assertFalse(changes.same_code("a.md", "a", "a"))
        self.assertFalse(changes.same_code("a.rs", None, "// New"))


class Tools(unittest.TestCase):
    def test_every_line_can_be_read(self) -> None:
        for name, system in (("uv", "windows-x86_64"), ("uv", "darwin-aarch64"), ("zizmor", "linux-x86_64")):
            number, digest, address = tool.find(name, system)
            self.assertIn(number, address)
            self.assertRegex(digest, r"^[0-9a-f]{64}$")
        with self.assertRaises(SystemExit):
            tool.find("uv", "plan9-mips")

    def test_only_the_program_is_unpacked(self) -> None:
        packed = io.BytesIO()
        with tarfile.open(fileobj=packed, mode="w:gz") as archive:
            for name, content in (("a/README", b"no"), ("a/thing", b"yes"), ("a/thing-completions", b"no")):
                member = tarfile.TarInfo(name)
                member.size = len(content)
                archive.addfile(member, io.BytesIO(content))
        self.assertEqual(tool.program(packed.getvalue(), "https://x/thing.tar.gz", "thing"), b"yes")


class Titles(unittest.TestCase):
    def test_conventional(self) -> None:
        for good in ("fix: a", "feat(python): b", "feat!: c", "fix(python, docs)!: d"):
            self.assertIsNotNone(title.TITLE.fullmatch(good), good)
        for bad in ("a", "Fix: a", "fix:a", "fix: ", "feature: a", "fix(): a", "fix: a\nb", "fix : a"):
            self.assertIsNone(title.TITLE.fullmatch(bad), bad)
        self.assertEqual([title.breaks(words) for words in ("feat!: a", "feat: a!", "a!: b")], [True, False, False])


class Releases(unittest.TestCase):
    text = "# Changelog\n\nWords.\n\n## Unreleased\n\nBy hand.\n\n## 0.1.0 - 2026-01-01\n\nThe first.\n"
    day = datetime.date(2026, 7, 1)

    def test_changelog(self) -> None:
        self.assertEqual(changelog.part(self.text, "0.1.0"), "The first.")
        self.assertIsNone(changelog.part(self.text, "0.1"))
        after = next_release.released(self.text, "0.1.1", self.day, "### Fixed\n\n- A \\1 thing")
        self.assertEqual(changelog.part(after, "Unreleased"), "")
        self.assertEqual(changelog.part(after, "0.1.1"), "By hand.\n\n### Fixed\n\n- A \\1 thing")
        self.assertEqual(changelog.part(after, "0.1.0"), "The first.")
        first = next_release.released("# Changelog\n\n## Unreleased\n\nAll.\n", "0.1.0", self.day, "")
        self.assertEqual(first, "# Changelog\n\n## Unreleased\n\n## 0.1.0 - 2026-07-01\n\nAll.\n")

    def test_version(self) -> None:
        self.assertRegex(version.current(), r"^\d+\.\d+\.\d+$")
        manifest, lock = ((version.ROOT / name).read_text(encoding="utf-8") for name in ("Cargo.toml", "Cargo.lock"))
        changed = version.change(manifest, lock, version.members(), "9.8.7")
        self.assertEqual(changed[0].count('version = "9.8.7"'), 1)
        self.assertEqual(changed[1].count('version = "9.8.7"'), len(version.members()))


class Packages(unittest.TestCase):
    def test_traces_of_the_machine(self) -> None:
        good = dict.fromkeys(
            [
                "p-1/PKG-INFO",
                "p-1/pyproject.toml",
                "p-1/Cargo.lock",
                "p-1/python/pileus/__init__.py",
                "p-1/crates/pileus/src/lib.rs",
                "p-1/COPYING",
                "p-1/COPYING.LESSER",
            ],
            b"words " * 100,
        )
        self.assertEqual(packages.problems("p.tar.gz", good), [])
        self.assertEqual(len(packages.problems("p.tar.gz", {**good, "p-1/COPYING": b"../../COPYING"})), 1)
        for path in (b"/home/someone/x", b"/var/home/someone", b"/Users/someone/x", b"C:\\Users\\someone"):
            self.assertEqual(len(packages.problems("p.tar.gz", {**good, "a": b"\0" + path})), 1, path)
        self.assertEqual(packages.problems("p.tar.gz", {**good, "a": b"/home/runner/work /home/ /Users/runner/x"}), [])
        for name in ("p-1/session.json", "p-1/__pycache__/a.pyc", "p-1/.env", "p-1/key.pem"):
            self.assertEqual(len(packages.problems("p.tar.gz", {**good, name: b""})), 1, name)
        self.assertEqual(len(packages.problems("p.tar.gz", {})), 7)

    def test_the_unwinder(self) -> None:
        def found(name: str, library: bytes) -> bool:
            return any("unwinder" in problem for problem in packages.problems(name, {"pileus/_core.abi3.so": library}))

        self.assertTrue(found("p-manylinux_2_28_x86_64.whl", b"\0libc.so.6\0"))
        self.assertFalse(found("p-manylinux_2_28_x86_64.whl", b"\0libc.so.6\0libgcc_s.so.1\0"))
        self.assertFalse(found("p-macosx_11_0_arm64.whl", b""))

    def test_every_system(self) -> None:
        names = ["pileus-1.0.0.crate", "pileus-1.0.0.tar.gz", "pileus-1.0.0-cp312-abi3-win_amd64.whl"]
        self.assertEqual(packages.missing(names, "1.0.0", every_system=False), [])
        self.assertEqual(len(packages.missing(names, "1.0.0", every_system=True)), 4)
        self.assertEqual(len(packages.missing(names, "1.0.1", every_system=False)), 6)


class Report(unittest.TestCase):
    def test_counting(self) -> None:
        printed = (
            "test result: ok. 5 passed; 0 failed; 1 ignored\nx\ntest result: FAILED. 7 passed; 2 failed; 0 ignored\n"
        )
        self.assertEqual(report.rust_tests(printed), (12, 2))
        xml = '<testsuites><testsuite tests="10" failures="1" errors="1" skipped="2"/></testsuites>'
        self.assertEqual(report.python_tests(xml), (6, 2))

    def test_all_only_if_it_is_all(self) -> None:
        self.assertEqual([report.Lines("", n, 1000).percent for n in (1000, 999, 0)], [100, 99, 0])


class Pages(unittest.TestCase):
    def test_links_lead_to_the_repository(self) -> None:
        text = "[a](DESIGN.md#b) [c](https://example.com) [d](#e) [f](crates/pileus)"
        there = f"{pages.SOURCE}/blob/main"
        wanted = f"[a]({there}/DESIGN.md#b) [c](https://example.com) [d](#e) [f]({there}/crates/pileus)"
        self.assertEqual(pages.with_full_links(text), wanted)

    def test_nothing_is_fetched_from_elsewhere(self) -> None:
        with tempfile.TemporaryDirectory() as folder:
            page, sheet = Path(folder, "index.html"), Path(folder, "all.css")
            page.write_text(
                '<link rel="canonical" href="https://a.example/"><a href="https://b.example">b</a><img src="own.svg">',
                encoding="utf-8",
            )
            sheet.write_text("a { background: url(data:image/png;base64,AAAA) }", encoding="utf-8")
            self.assertEqual(pages.fetched_from_elsewhere(Path(folder)), [])
            page.write_text('<script src="//c.example/x.js"></script>', encoding="utf-8")
            sheet.write_text("@import url('https://fonts.example/x');", encoding="utf-8")
            self.assertEqual(
                pages.fetched_from_elsewhere(Path(folder)),
                ["index.html: //c.example/x.js", "all.css: https://fonts.example/x"],
            )


class GitHub:
    """A fake of GitHub's API. It stores settings and returns additional values, as GitHub does."""

    def __init__(self, visibility: str, *, has_rules: bool = True) -> None:
        here = "repos/somebody/pileus"
        self.stored: dict[str, Any] = {
            here: {"visibility": visibility, "has_wiki": True, "id": 1},
            "user": {"id": 7},
            f"{here}/codeowners/errors": {"errors": []},
        }
        if has_rules:
            self.stored[f"{here}/rulesets"] = []
        self.writes = 0

    def ask(self, method: str, path: str, body: Any = None) -> Any:
        path = path.partition("?")[0]
        if method == "GET":
            if path not in self.stored:
                raise settings.RefusedError(path)
            return self.stored[path]
        self.writes += 1
        if path.endswith(("-alerts", "-fixes", "-reporting", "-releases")):
            if body is not None:
                raise settings.RefusedError(f"{path} takes no body")
            body = {"enabled": True}
        if path.endswith("/rulesets"):
            body = body | {"id": len(self.stored[path]) + 1, "rules": body["rules"][::-1]}
            self.stored[path].append(body)
            path = f"{path}/{body['id']}"
        elif path.endswith("/deployment-branch-policies"):
            self.stored[path]["branch_policies"].append(body)
            return body
        elif "/environments/" in path:
            self.stored.setdefault(f"{path}/deployment-branch-policies", {"branch_policies": []})
            rules = [{"type": "required_reviewers"}] if "reviewers" in body else []
            body = {"protection_rules": rules, "can_admins_bypass": True}
        self.stored[path] = self.stored.get(path, {}) | (body or {})
        return self.stored[path]


class Settings(unittest.TestCase):
    def test_a_public_repository(self) -> None:
        github = GitHub("public")
        with mock.patch.object(settings, "ask", github.ask):
            before, _ = settings.work("somebody/pileus", only_check=True)
            self.assertEqual(github.writes, 0)
            self.assertGreater(len(before), 15)
            after, later = settings.work("somebody/pileus", only_check=False)
            self.assertEqual((after, later), ([f"Environment 'release': {settings.BY_HAND}"], []))
            # Applying the settings again changes nothing.
            self.assertEqual(settings.work("somebody/pileus", only_check=False), (after, later))
            self.assertEqual(len(github.stored["repos/somebody/pileus/rulesets"]), 4)

            github.stored["repos/somebody/pileus/environments/release"]["can_admins_bypass"] = False
            self.assertEqual(settings.work("somebody/pileus", only_check=True), ([], []))
            github.stored["repos/somebody/pileus"]["allow_merge_commit"] = True
            github.stored["repos/somebody/pileus/rulesets/1"]["enforcement"] = "disabled"
            self.assertEqual(len(settings.work("somebody/pileus", only_check=True)[0]), 2)

    def test_a_private_repository(self) -> None:
        for has_rules in (True, False):
            github = GitHub("private", has_rules=has_rules)
            with mock.patch.object(settings, "ask", github.ask):
                problems, later = settings.work("somebody/pileus", only_check=False)
            self.assertEqual(problems, [])
            self.assertIn("CodeQL", later)
            self.assertEqual("the rulesets" in later, not has_rules)
            self.assertEqual(len(github.stored.get("repos/somebody/pileus/rulesets", [])), 4 if has_rules else 0)
            # Not applied to a private repository.
            for path in ("code-scanning/default-setup", "pages", "environments/release"):
                self.assertNotIn(f"repos/somebody/pileus/{path}", github.stored)

    def test_who_owns_the_code(self) -> None:
        github = GitHub("public")
        there = "repos/somebody/pileus/codeowners/errors"
        with mock.patch.object(settings, "ask", github.ask):
            self.assertEqual(settings.owners("somebody/pileus"), [])
            github.stored[there] = {"errors": [{"line": 2, "kind": "Unknown owner"}]}
            self.assertEqual(settings.owners("somebody/pileus"), [".github/CODEOWNERS, line 2: Unknown owner"])
            del github.stored[there]
            self.assertEqual(len(settings.owners("somebody/pileus")), 1)


if __name__ == "__main__":
    unittest.main()
