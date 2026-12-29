"""Applies or checks the settings of the GitHub repository.

`python3 ci/settings.py parry-jack/pileus` applies them, and `--check` only compares. Needs `gh`, signed in as an
administrator of the repository.

Settings that require a public repository are skipped while it is private, and listed at the end.
"""

import json
import subprocess
import sys
import time
from pathlib import Path
from typing import Any, NamedTuple

import actions

ROOT = Path(__file__).resolve().parent.parent
# The API has no setting for this.
BY_HAND = 'In the environment "release", administrators must not be able to bypass the protection rules'


class Setting(NamedTuple):
    what: str
    path: str
    wanted: dict[str, Any] | None
    """The expected response. None if any successful response means that the setting is on."""
    method: str = "PUT"
    public_only: bool = False
    has_body: bool = True
    """False if the request itself turns the setting on. GitHub refuses a body there."""


class RefusedError(Exception):
    """An error response from GitHub."""


def ask(method: str, path: str, body: object = None) -> Any:
    command = ["gh", "api", "--method", method, path] + (["--input", "-"] if body is not None else [])
    text = None if body is None else json.dumps(body)
    done = subprocess.run(command, input=text, capture_output=True, text=True, check=False)
    if done.returncode:
        raise RefusedError(f"{method} {path}: {done.stderr.strip()}")
    return json.loads(done.stdout) if done.stdout.strip() else None


def settings(repository: str, *, is_public: bool) -> list[Setting]:
    """The settings that take one request each."""
    owner, name = repository.split("/")
    here = f"repos/{repository}"
    # Private repositories don't support a list of allowed actions. There, only ci/actions.py enforces it.
    allowed = {
        "github_owned_allowed": not is_public,
        "verified_allowed": False,
        "patterns_allowed": sorted(f"{action}@*" for action in actions.listed()) if is_public else [],
    }
    general = {
        "description": "A client for iCloud Photos, for Rust and Python. Not affiliated with Apple",
        "homepage": f"https://{owner.lower()}.github.io/{name}/",
        "has_wiki": False,
        "has_projects": False,
        "allow_squash_merge": True,
        "allow_merge_commit": False,
        "allow_rebase_merge": False,
        "allow_auto_merge": False,
        "allow_update_branch": True,
        "delete_branch_on_merge": True,
        # Releases are derived from titles. Commit bodies must not end up in the changelog.
        "squash_merge_commit_title": "PR_TITLE",
        "squash_merge_commit_message": "BLANK",
    }
    on = {"status": "enabled"}
    scanning = {"security_and_analysis": {"secret_scanning": on, "secret_scanning_push_protection": on}}
    workflows = {
        "default_workflow_permissions": "read",
        # Required to open pull requests from a workflow. Its approvals don't count, since it isn't a code owner.
        "can_approve_pull_request_reviews": True,
    }
    return [
        Setting("general settings", here, general, "PATCH"),
        Setting("secret scanning and push protection", here, scanning, "PATCH", public_only=True),
        Setting(
            "only allowed actions, pinned by commit",
            f"{here}/actions/permissions",
            {"enabled": True, "allowed_actions": "selected", "sha_pinning_required": True},
        ),
        Setting("the list of allowed actions", f"{here}/actions/permissions/selected-actions", allowed),
        Setting("read-only workflow permissions", f"{here}/actions/permissions/workflow", workflows),
        Setting(
            "approval for workflows of external contributors",
            f"{here}/actions/permissions/fork-pr-contributor-approval",
            {"approval_policy": "all_external_contributors"},
            public_only=True,
        ),
        Setting("vulnerability alerts", f"{here}/vulnerability-alerts", None, has_body=False),
        Setting("security updates", f"{here}/automated-security-fixes", {"enabled": True}, has_body=False),
        Setting(
            "private vulnerability reports",
            f"{here}/private-vulnerability-reporting",
            {"enabled": True},
            public_only=True,
            has_body=False,
        ),
        Setting("immutable releases", f"{here}/immutable-releases", {"enabled": True}, has_body=False),
        Setting(
            "CodeQL",
            f"{here}/code-scanning/default-setup",
            {"state": "configured", "query_suite": "extended"},
            "PATCH",
            public_only=True,
        ),
    ]


def differences(wanted: Any, found: Any, where: str = "") -> list[str]:
    """Where the response differs from the expected values. Additional values are ignored."""
    if isinstance(wanted, dict) and isinstance(found, dict):
        parts = [differences(value, found.get(name), f"{where}.{name}") for name, value in wanted.items()]
        return [part for some in parts for part in some]
    if isinstance(wanted, list) and isinstance(found, list) and len(wanted) == len(found):
        if all(not isinstance(value, dict) for value in wanted):
            wanted, found = sorted(wanted), sorted(found)
        parts = [differences(value, found[n], f"{where}[{n}]") for n, value in enumerate(wanted)]
        return [part for some in parts for part in some]
    return [] if wanted == found else [f"{where.removeprefix('.')} is {found!r} and should be {wanted!r}"]


def in_order(ruleset: dict[str, Any]) -> dict[str, Any]:
    """A ruleset with sorted rules, since GitHub's order varies."""
    return ruleset | {"rules": sorted(ruleset["rules"], key=lambda rule: str(rule["type"]))}


def rulesets(repository: str, *, only_check: bool) -> list[str]:
    here, problems = f"repos/{repository}/rulesets", []
    there = {ruleset["name"]: ruleset["id"] for ruleset in ask("GET", f"{here}?per_page=100")}
    for file in sorted((ROOT / ".github/rulesets").glob("*.json")):
        wanted = json.loads(file.read_text(encoding="utf-8"))
        number = there.pop(wanted["name"], None)
        if not only_check:
            made = ask("POST", here, wanted) if number is None else ask("PUT", f"{here}/{number}", wanted)
            number = made["id"]
        if number is None:
            problems.append(f"Ruleset {wanted['name']!r} is missing")
            continue
        found = differences(in_order(wanted), in_order(ask("GET", f"{here}/{number}")))
        problems += [f"Ruleset {wanted['name']!r}: {problem}" for problem in found]
    return problems + [f"Ruleset {name!r} is not in .github/rulesets" for name in there]


def environment(
    repository: str, name: str, ref: dict[str, str], reviewer: int | None, *, only_check: bool
) -> list[str]:
    """An environment limited to one branch or tag pattern, with an optional required reviewer."""
    here = f"repos/{repository}/environments/{name}"
    policies = f"{here}/deployment-branch-policies"
    if not only_check:
        body: dict[str, Any] = {
            "deployment_branch_policy": {"protected_branches": False, "custom_branch_policies": True}
        }
        if reviewer is not None:
            body["reviewers"] = [{"type": "User", "id": reviewer}]
        ask("PUT", here, body)
        if not any(policy["name"] == ref["name"] for policy in ask("GET", policies)["branch_policies"]):
            ask("POST", policies, ref)
    try:
        found = ask("GET", here)
    except RefusedError:
        return [f"Environment {name!r} is missing"]
    names = [policy["name"] for policy in ask("GET", policies)["branch_policies"]]
    problems = differences([ref["name"]], names, "allowed branches and tags")
    rules = {rule["type"]: rule for rule in found["protection_rules"]}
    if reviewer is not None:
        if "required_reviewers" not in rules:
            problems.append("no required reviewer")
        if found.get("can_admins_bypass", True):
            problems.append(BY_HAND)
    return [f"Environment {name!r}: {problem}" for problem in problems]


def owners(repository: str) -> list[str]:
    """Errors in CODEOWNERS, which GitHub otherwise ignores silently."""
    try:
        errors = ask("GET", f"repos/{repository}/codeowners/errors")["errors"]
    except RefusedError:
        return [".github/CODEOWNERS is missing on the main branch"]
    return [f".github/CODEOWNERS, line {error['line']}: {error['kind']}" for error in errors]


def pages(repository: str, *, only_check: bool) -> list[str]:
    here, wanted = f"repos/{repository}/pages", {"build_type": "workflow"}
    try:
        found = ask("GET", here)
    except RefusedError:
        if only_check:
            return ["GitHub Pages is off"]
        found = ask("POST", here, wanted)
    if not only_check and differences(wanted, found):
        ask("PUT", here, wanted)
        found = ask("GET", here)
    return [f"GitHub Pages: {problem}" for problem in differences(wanted, found)]


def work(repository: str, *, only_check: bool) -> tuple[list[str], list[str]]:
    """Applies or checks everything. Returns the problems, and what needs a public repository."""
    is_public = ask("GET", f"repos/{repository}")["visibility"] == "public"
    problems, later = [], []
    for setting in settings(repository, is_public=is_public):
        if setting.public_only and not is_public:
            later.append(setting.what)
            continue
        if not only_check:
            ask(setting.method, setting.path, setting.wanted if setting.has_body else None)
        try:
            found = ask("GET", setting.path)
        except RefusedError as error:
            problems.append(f"{setting.what}: {error}")
            continue
        if setting.wanted is not None:
            problems += [f"{setting.what}: {problem}" for problem in differences(setting.wanted, found)]
    problems += owners(repository)
    try:
        problems += rulesets(repository, only_check=only_check)
    except RefusedError:
        # Rulesets on private repositories need a paid plan.
        if is_public:
            raise
        later.append("the rulesets")
    if not is_public:
        # The site would be public, and releases couldn't require approval.
        return problems, [*later, "the environments", "GitHub Pages"]
    me = ask("GET", "user")["id"]
    problems += environment(repository, "release", {"name": "v*", "type": "tag"}, me, only_check=only_check)
    problems += environment(repository, "github-pages", {"name": "main", "type": "branch"}, None, only_check=only_check)
    problems += pages(repository, only_check=only_check)
    return problems, later


def main() -> None:
    names = [argument for argument in sys.argv[1:] if not argument.startswith("--")]
    if len(names) != 1 or names[0].count("/") != 1 or set(sys.argv[1:]) - {*names, "--check"}:
        sys.exit(__doc__)
    only_check = "--check" in sys.argv
    try:
        problems, later = work(names[0], only_check=only_check)
        # GitHub can return the old values for a few seconds after a change.
        for _ in range(0 if only_check else 5):
            if not problems:
                break
            time.sleep(3)
            problems, later = work(names[0], only_check=True)
    except RefusedError as error:
        sys.exit(str(error))
    if later:
        print("Skipped until the repository is public:\n" + "\n".join(f"- {what}" for what in later))
    if problems:
        sys.exit("Problems:\n" + "\n".join(f"- {problem}" for problem in problems))
    print("All settings are correct")


if __name__ == "__main__":
    main()
