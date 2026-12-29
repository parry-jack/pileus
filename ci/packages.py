"""Checks the built packages: `python3 ci/packages.py DIR`. `--all` requires the wheels of all systems.

A package must contain all required files, no unwanted ones, and no paths of the build machine.
"""

import io
import re
import sys
import tarfile
import zipfile
from pathlib import Path

import version

WHEELS = (
    "manylinux_2_28_x86_64",
    "manylinux_2_28_aarch64",
    "macosx_[0-9_]+_x86_64",
    "macosx_[0-9_]+_arm64",
    "win_amd64",
)
# Home folders. A wheel's SBOM contains the path of its build folder, so wheels not built on GitHub (user `runner`) are
# rejected.
FOLDERS = re.compile(
    rb"(?:/var)?/home/(?!runner\b)[\w.-]+|/Users/(?!runner\b)[\w.-]+|[A-Za-z]:\\+Users\\+(?!runner)[\w.-]+"
)
# Local files that must not be published.
UNWANTED = re.compile(
    r"(?:^|/)(?:session\.json|\.env|\.git|\.venv|__pycache__|target|\.DS_Store|.*\.(?:pem|key|pyc|rej))(?:/|$)"
)

NEEDED = {
    ".whl": [r"pileus/__init__\.py", r"pileus/_core(\.abi3\.so|\.pyd)", r"pileus/_core\.pyi", r"pileus/py\.typed",
             r".*/licenses/COPYING", r".*/licenses/COPYING\.LESSER", r".*/licenses/THIRD_PARTY\.md",
             r".*/licenses/licenses/rust-crates\.txt"],
    ".crate": [r"[^/]+/src/lib\.rs", r"[^/]+/Cargo\.lock", r"[^/]+/README\.md", r"[^/]+/COPYING", r"[^/]+/COPYING\.LESSER",
               r"[^/]+/THIRD_PARTY\.md"],
    ".gz": [r"[^/]+/PKG-INFO", r"[^/]+/pyproject\.toml", r"[^/]+/Cargo\.lock", r".*/pileus/__init__\.py",
            r".*/crates/pileus/src/lib\.rs", r".*COPYING", r".*COPYING\.LESSER"],
}  # fmt: skip


def contents(path: Path) -> dict[str, bytes]:
    if path.suffix == ".whl":
        with zipfile.ZipFile(path) as archive:
            return {name: archive.read(name) for name in archive.namelist()}
    with tarfile.open(fileobj=io.BytesIO(path.read_bytes())) as archive:
        files = [(member.name, archive.extractfile(member)) for member in archive if member.isfile()]
        return {name: file.read() for name, file in files if file is not None}


def problems(name: str, files: dict[str, bytes]) -> list[str]:
    """The problems of one package."""
    needed = NEEDED[Path(name).suffix]
    found = [f"{what} is missing" for what in needed if not any(re.fullmatch(what, file) for file in files)]
    found += [f"unwanted file {file}" for file in files if UNWANTED.search(file)]
    for file, content in files.items():
        # An unresolved symbolic link or an empty file isn't a licence.
        if (
            re.search(r"(?:^|/)(?:COPYING(?:\.LESSER)?|THIRD_PARTY\.md|licenses/[^/]+\.txt)$", file)
            and len(content) < 500
        ):
            found.append(f"{file} is incomplete")
        folders = sorted({match.decode(errors="replace") for match in FOLDERS.findall(content)})
        if folders:
            found.append(f"{file} contains the path {', '.join(folders)}")
        # Without it, Python 3.12 can crash at exit. See `ci/build.sh`.
        if "manylinux" in name and file.endswith(".so") and b"\0libgcc_s.so.1\0" not in content:
            found.append(f"{file} doesn't use the system's stack unwinder")
    return [f"{name}: {problem}" for problem in found]


def missing(names: list[str], number: str, *, every_system: bool) -> list[str]:
    """Missing and unexpected packages."""
    wanted = [rf"pileus-{re.escape(number)}\.crate", rf"pileus-{re.escape(number)}\.tar\.gz"]
    wheels = WHEELS if every_system else ("[a-z0-9_]+",)
    wanted += [rf"pileus-{re.escape(number)}-cp312-abi3-{system}\.whl" for system in wheels]
    found = [f"Missing: {what}" for what in wanted if not any(re.fullmatch(what, name) for name in names)]
    return found + [f"Unexpected: {name}" for name in names if not any(re.fullmatch(what, name) for what in wanted)]


def main() -> None:
    paths = sorted(path for path in Path(sys.argv[1]).iterdir() if path.is_file())
    found = missing([path.name for path in paths], version.current(), every_system="--all" in sys.argv[2:])
    for path in paths:
        files = contents(path)
        print(f"{path.name}: {path.stat().st_size // 1024} KiB, {len(files)} files")
        for name in sorted(files):
            print(f"    {name}")
        found += problems(path.name, files)
    if found:
        sys.exit("\n".join(found))
    print("All packages are complete")


if __name__ == "__main__":
    main()
