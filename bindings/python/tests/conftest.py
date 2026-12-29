"""Fixtures: the program `fake-icloud`, its control interface, and signed-in clients."""

import base64
import http.client
import json
import os
import signal
import subprocess
import sys
import textwrap
import time
import urllib.parse
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import Any

import pytest

from pileus import CodeChallenge, Endpoints, ICloud, Library, PhotoId

HERE = Path(__file__).parent
WORKSPACE = HERE.parents[2]
ACCOUNT, PASSWORD, CODE = "someone@example.com", "correct horse", "123456"
PERSONAL, SHARED = "PrimarySync", "SharedSync-1"


class Fake:
    """The control interface of `fake-icloud`. See `docs/fake-icloud.md`."""

    account, password, code = ACCOUNT, PASSWORD, CODE
    personal, shared = PERSONAL, SHARED

    def __init__(self, addresses: dict[str, str]) -> None:
        self.endpoints = Endpoints(auth=addresses["auth"], setup=addresses["setup"], home=addresses["home"])
        self.control = urllib.parse.urlsplit(addresses["control"])

    def ask(self, what: str, body: object = None, method: str = "POST") -> Any:
        connection = http.client.HTTPConnection(self.control.netloc, timeout=10)
        try:
            data = None if body is None else json.dumps(body)
            connection.request(method, f"{self.control.path}/{what}", data)
            answer = connection.getresponse()
            result = json.loads(answer.read())
        finally:
            connection.close()
        assert answer.status == 200, result
        return result

    @property
    def state(self) -> Any:
        return self.ask("state", method="GET")

    def count(self, operation: str) -> int:
        return self.state["counts"].get(operation, 0)

    def switch(self, **switches: object) -> None:
        self.ask("switches", switches)

    def photo(self, name: str, data: bytes = b"a photo", library: str = PERSONAL, file: str = "original") -> PhotoId:
        content = base64.b64encode(data).decode()
        self.ask("photo", {"library": library, "name": name, "bytes": content, "file": file})
        return PhotoId(name, f"m-{name}")

    def file(self, name: str, file: str = "original", library: str = PERSONAL) -> bytes | None:
        content = self.ask("file", {"library": library, "name": name, "file": file})["bytes"]
        return None if content is None else base64.b64decode(content)

    def record(self, name: str, library: str = PERSONAL) -> Any:
        """The fields of a record."""
        records = self.state["libraries"][library]["records"]
        return next(record["fields"] for record in records if record["recordName"] == name)

    def photos(self, library: str = PERSONAL) -> list[str]:
        return self.state["libraries"][library]["photos"]

    def fail(self, operation: str, status: int, body: object = None, times: int = 1, **headers: str) -> None:
        headers = {name.replace("_", "-"): value for name, value in headers.items()}
        what = {"operation": operation, "status": status, "body": body or {}, "times": times, "headers": headers}
        self.ask("fail", what)

    def lose(self, operation: str) -> None:
        self.ask("lose", {"operation": operation})

    def stall(self, operation: str, times: int = 1) -> None:
        self.ask("stall", {"operation": operation, "times": times})

    def wait_for(self, operation: str, count: int = 1) -> None:
        """Waits until this many requests for an operation have arrived."""
        until(lambda: self.count(operation) >= count, f"{count} requests for {operation}")

    def new(self, *, timeout: float = 10, **options: Any) -> ICloud:
        return ICloud(timeout=timeout, endpoints=self.endpoints, **options)

    def sign_in(self, icloud: ICloud) -> ICloud:
        challenge = icloud.sign_in(ACCOUNT, PASSWORD)
        if challenge is not None:
            assert isinstance(challenge, CodeChallenge)
            challenge.submit_code(CODE)
        return icloud


def until(what: Callable[[], object], words: str = "it", seconds: float = 10) -> None:
    end = time.monotonic() + seconds
    while not what():
        assert time.monotonic() < end, f"waited too long for {words}"
        time.sleep(0.01)


def lock(path: Path) -> None:
    """Prevents creating a file. On Windows, folder permissions don't."""
    if sys.platform == "win32":
        path.mkdir()
    else:
        path.parent.chmod(0o500)


def unlock(path: Path) -> None:
    if sys.platform == "win32":
        path.rmdir()
    else:
        path.parent.chmod(0o700)


def interrupt(process: subprocess.Popen[str]) -> None:
    """Sends Ctrl-C. On Windows, only Ctrl-Break can be sent to another process."""
    process.send_signal(signal.CTRL_BREAK_EVENT if sys.platform == "win32" else signal.SIGINT)


@pytest.fixture(scope="session")
def fake_program() -> Path:
    """The path of `fake-icloud`, from the variable `FAKE_ICLOUD` or built with cargo."""
    if given := os.environ.get("FAKE_ICLOUD"):
        return Path(given)
    command = ["cargo", "build", "-q", "-p", "fake-icloud", "--message-format=json-render-diagnostics"]
    built = subprocess.run(command, cwd=WORKSPACE, check=True, stdout=subprocess.PIPE, text=True).stdout
    programs = [message.get("executable") for message in map(json.loads, built.splitlines())]
    return Path(next(program for program in programs if program))


@contextmanager
def running(fake_program: Path) -> Iterator[Fake]:
    with subprocess.Popen([fake_program], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as process:
        assert process.stdout is not None
        yield Fake(json.loads(process.stdout.readline()))
        assert process.stdin is not None
        process.stdin.close()


@pytest.fixture(scope="session")
def running_fake(fake_program: Path) -> Iterator[Fake]:
    with running(fake_program) as fake:
        yield fake


@pytest.fixture
def own_fake(fake_program: Path) -> Iterator[Fake]:
    """A separate server for tests that cause long rate limits, which the client remembers by URL."""
    with running(fake_program) as fake:
        fake.switch(first_try_refused=False)
        yield fake


@pytest.fixture
def fake(running_fake: Fake) -> Iterator[Fake]:
    """A reset iCloud. The test fails if the client sent an invalid request."""
    running_fake.ask("reset")
    running_fake.switch(first_try_refused=False, upload_ms=0, change_ms=0)
    yield running_fake
    assert running_fake.state["complaints"] == []


@pytest.fixture
def icloud(fake: Fake) -> Iterator[ICloud]:
    """A signed-in client."""
    with fake.new() as icloud:
        yield fake.sign_in(icloud)


@pytest.fixture
def personal(icloud: ICloud) -> Library:
    return icloud.photos.personal_library()


@pytest.fixture
def shared(icloud: ICloud) -> Library:
    library = icloud.photos.shared_library()
    assert library is not None
    return library


@pytest.fixture
def program(fake: Fake, tmp_path: Path) -> Callable[..., subprocess.Popen[str]]:
    """Starts a separate Python process with `icloud`, `personal`, `say` and `os` defined."""
    session = tmp_path / "program.json"
    with fake.new() as icloud:
        fake.sign_in(icloud)
        assert icloud.session is not None
        icloud.session.save(session)

    def start(code: str) -> subprocess.Popen[str]:
        head = f"""
            import os, signal, sys, threading, time, warnings
            from pileus import *
            # Shells ignore SIGINT for background processes, which children inherit.
            signal.signal(signal.SIGINT, signal.default_int_handler)
            if sys.platform == "win32": signal.signal(signal.SIGBREAK, signal.default_int_handler)
            def say(*words): print(*words, flush=True)
            icloud = ICloud(Session.load({str(session)!r}), timeout=30, endpoints={fake.endpoints!r})
            personal = icloud.photos.personal_library()
        """
        text = textwrap.dedent(head) + textwrap.dedent(code)
        # Use a separate folder, so tests can check which files are left.
        folder = tmp_path / "program"
        folder.mkdir(exist_ok=True)
        options: dict[str, Any] = {"stdout": subprocess.PIPE, "stderr": subprocess.PIPE}
        if sys.platform == "win32":
            # Otherwise Ctrl-Break would also end the test run.
            options["creationflags"] = subprocess.CREATE_NEW_PROCESS_GROUP
        return subprocess.Popen([sys.executable, "-c", text], cwd=folder, text=True, **options)

    return start
