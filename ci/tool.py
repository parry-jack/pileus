"""Downloads tools and adds them to PATH for later steps: `python3 ci/tool.py uv git-cliff`.

Versions and checksums come from tools.txt, so a replaced release on GitHub is rejected.
"""

import hashlib
import io
import os
import platform
import stat
import sys
import tarfile
import tempfile
import urllib.request
import zipfile
from pathlib import Path

LIST = Path(__file__).with_name("tools.txt")


def here() -> str:
    machine = {"amd64": "x86_64", "arm64": "aarch64"}.get(platform.machine().lower(), platform.machine().lower())
    return f"{platform.system().lower()}-{machine}"


def find(name: str, system: str) -> tuple[str, str, str]:
    """The version, sha256 and URL of a tool."""
    for line in LIST.read_text(encoding="utf-8").splitlines():
        if line and not line.startswith("#"):
            called, version, there, digest, address = line.split()
            if (called, there) == (name, system):
                return version, digest, address
    sys.exit(f"{name} for {system} is not in {LIST}")


def program(packed: bytes, address: str, name: str) -> bytes:
    """Extracts only the tool's executable from an archive."""
    file = f"{name}.exe" if address.endswith(".zip") else name
    if address.endswith(".zip"):
        with zipfile.ZipFile(io.BytesIO(packed)) as archive:
            (found,) = (entry for entry in archive.namelist() if Path(entry).name == file)
            return archive.read(found)
    with tarfile.open(fileobj=io.BytesIO(packed)) as archive:
        (member,) = (entry for entry in archive if entry.isfile() and Path(entry.name).name == file)
        content = archive.extractfile(member)
        assert content is not None
        return content.read()


def main() -> None:
    folder = Path(os.environ.get("RUNNER_TEMP") or tempfile.gettempdir()) / "tools"
    folder.mkdir(exist_ok=True)
    for name in sys.argv[1:]:
        version, digest, address = find(name, here())
        with urllib.request.urlopen(address, timeout=60) as answer:
            packed = answer.read()
        if (found := hashlib.sha256(packed).hexdigest()) != digest:
            sys.exit(f"{address} has the sha256 {found}, expected {digest}")
        target = folder / (f"{name}.exe" if address.endswith(".zip") else name)
        target.write_bytes(program(packed, address, name))
        target.chmod(target.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
        print(f"{name} {version}, sha256 {digest}")
    if path := os.environ.get("GITHUB_PATH"):
        with Path(path).open("a", encoding="utf-8") as file:
            print(folder, file=file)
    else:
        print(f"Installed in {folder}")


if __name__ == "__main__":
    main()
