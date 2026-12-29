"""The session and its file."""

import contextlib
import errno
import json
import os
import stat
import sys
import threading
import time
from pathlib import Path
from types import SimpleNamespace

import pytest

import pileus as ic

from .conftest import lock, unlock

STORED = '{"version": 1, "account": "someone@example.com", "client": "auth-1", "token": "secret-token"}'


def put(path: Path, content: str | bytes) -> None:
    """Writes a file that only its owner can read."""
    path.touch(0o600)
    path.write_bytes(content.encode() if isinstance(content, str) else content)


def test_json():
    session = ic.Session.from_json(STORED)
    assert session.apple_account == "someone@example.com"
    again = ic.Session.from_json(session.to_json())
    assert again == session
    assert again != ic.Session.from_json(STORED.replace("secret", "other"))
    assert session != STORED
    with pytest.raises(TypeError):
        hash(session)
    with pytest.raises(TypeError):
        ic.Session()


@pytest.mark.parametrize("text", ["", "{}", "null", '{"version": 2, "account": "secret"}', '{"version": 1}', "secret"])
def test_what_is_no_session(text, tmp_path):
    with pytest.raises(ValueError) as caught:
        ic.Session.from_json(text)
    assert "secret" not in repr(caught.value)
    put(tmp_path / "s", text)
    with pytest.raises(ValueError, match="session") as caught:
        ic.ICloud.open(tmp_path / "s")
    assert "secret" not in repr(caught.value)


def test_a_file_that_is_no_text(tmp_path):
    put(tmp_path / "s", b"secret\xff")
    with pytest.raises(ValueError) as caught:
        ic.Session.load(tmp_path / "s")
    assert type(caught.value) is ValueError
    assert caught.value.__context__ is None


# Windows uses the folder's permissions.
has_modes = pytest.mark.skipif(sys.platform == "win32", reason="Windows has no such modes")


def mode(path: Path) -> int:
    return stat.S_IMODE(path.stat().st_mode)


def is_private(path: Path) -> bool:
    return sys.platform == "win32" or mode(path) == 0o600


def test_save_and_load(tmp_path):
    path = tmp_path / "s.json"
    path.write_text("old")
    path.chmod(0o644)
    session = ic.Session.from_json(STORED)
    session.save(path)
    assert ic.Session.load(str(path)) == session
    assert is_private(path)
    assert os.listdir(tmp_path) == ["s.json"]
    # A symbolic link is kept.
    link = tmp_path / "link"
    link.symlink_to(path)
    path.write_text("old")
    session.save(link)
    assert link.is_symlink()
    assert ic.Session.load(path) == session


def test_links(tmp_path):
    session = ic.Session.from_json(STORED)
    folder = tmp_path / "folder"
    folder.mkdir()
    # A chain of relative links to a file that doesn't exist yet.
    (tmp_path / "first").symlink_to(Path("folder", "second"))
    (folder / "second").symlink_to("third")
    session.save(tmp_path / "first")
    assert sorted(os.listdir(folder)) == ["second", "third"]
    assert not (folder / "third").is_symlink()
    assert ic.Session.load(tmp_path / "first") == session
    (tmp_path / "round").symlink_to("round")
    with pytest.raises(OSError) as caught:
        session.save(tmp_path / "round")
    assert caught.value.errno == errno.ELOOP


def owned_by(monkeypatch, name: str, owner: int) -> None:
    """Makes a file appear to belong to another user."""

    def pretend(look):
        def looked(what, *args, **options):
            status = look(what, *args, **options)
            path = os.readlink(f"/proc/self/fd/{what}") if isinstance(what, int) else os.fspath(what)
            if os.path.basename(path) != name:
                return status
            return SimpleNamespace(st_mode=status.st_mode, st_uid=owner, st_size=status.st_size)

        return looked

    monkeypatch.setattr(os, "fstat", pretend(os.fstat))
    monkeypatch.setattr(os, "lstat", pretend(os.lstat))


@pytest.mark.skipif(sys.platform != "linux", reason="looks into /proc")
def test_what_somebody_else_has_put_there(tmp_path, monkeypatch):
    monkeypatch.setattr(os, "geteuid", lambda: 1000)
    session = ic.Session.from_json(STORED)
    (tmp_path / "link").symlink_to("precious")
    session.save(tmp_path / "s")
    put(tmp_path / "precious", "precious")
    with monkeypatch.context() as patch:
        owned_by(patch, "s", 1001)
        with pytest.raises(PermissionError, match="another user") as caught:
            ic.ICloud.open(tmp_path / "s")
        assert caught.value.filename == str(tmp_path / "s")
        # Root can read files of any user.
        patch.setattr(os, "geteuid", lambda: 0)
        assert ic.Session.load(tmp_path / "s") == session
    with monkeypatch.context() as patch:
        owned_by(patch, "link", 1001)
        with pytest.raises(PermissionError, match="another user"):
            session.save(tmp_path / "link")
        assert (tmp_path / "precious").read_text() == "precious"
    for owner in (0, 1000):
        with monkeypatch.context() as patch:
            owned_by(patch, "s", owner)
            assert ic.Session.load(tmp_path / "s") == session
        with monkeypatch.context() as patch:
            owned_by(patch, "link", owner)
            session.save(tmp_path / "link")
        with monkeypatch.context() as patch:
            owned_by(patch, "precious", 1000)
            assert ic.Session.load(tmp_path / "precious") == session


@has_modes
@pytest.mark.parametrize("others", [0o640, 0o604, 0o602, 0o620])
def test_a_file_that_others_can_read_or_change(fake, icloud, tmp_path, others):
    path = tmp_path / "s"
    icloud.session.save(path)
    path.chmod(others)
    with pytest.warns(ic.SessionExposedWarning, match="chmod 600") as caught:
        opened = ic.ICloud.open(path, endpoints=fake.endpoints)
    assert caught[0].filename == __file__
    opened.photos.libraries()
    # Reading keeps the mode, and writing corrects it.
    assert mode(path) == others
    opened.session.save(path)
    assert mode(path) == 0o600


@has_modes
def test_the_file_is_never_readable_for_others(tmp_path, monkeypatch):
    modes = []
    replace = os.replace

    def spy(source, target):
        modes.append(stat.S_IMODE(os.stat(source).st_mode))
        replace(source, target)

    monkeypatch.setattr(os, "replace", spy)
    before = os.umask(0)
    try:
        ic.Session.from_json(STORED).save(tmp_path / "s")
    finally:
        os.umask(before)
    assert modes == [0o600]


def test_nothing_is_left_of_a_file_that_could_not_be_written(tmp_path, monkeypatch):
    path = tmp_path / "s"
    path.write_text("old")

    def fail(*_):
        raise KeyboardInterrupt

    monkeypatch.setattr(os, "replace", fail)
    with pytest.raises(KeyboardInterrupt):
        ic.Session.from_json(STORED).save(path)
    assert path.read_text() == "old"
    assert os.listdir(tmp_path) == ["s"]


def test_open_keeps_the_session(fake, tmp_path):
    path = tmp_path / "session.json"
    with ic.ICloud.open(path, endpoints=fake.endpoints) as icloud:
        assert not path.exists()
        challenge = icloud.sign_in(fake.account, fake.password)
        assert not path.exists()
        challenge.submit_code(fake.code)
        assert is_private(path)
        assert ic.Session.load(path) == icloud.session
    with ic.ICloud.open(str(path), endpoints=fake.endpoints) as icloud:
        assert icloud.apple_account == fake.account
        icloud.photos.libraries()
    assert fake.state["sessions"] == 1


def test_a_call_that_fails_keeps_the_session_too(fake, tmp_path):
    path = tmp_path / "session.json"
    with ic.ICloud.open(path, endpoints=fake.endpoints) as icloud:
        fake.sign_in(icloud)
        personal = icloud.photos.personal_library()
        before = path.read_text()
        fake.ask("end-sessions")
        fake.fail("records/lookup", 421)  # signed out, and refused again after the refresh
        fake.fail("records/lookup", 400)
        with pytest.raises(ic.RefusedError):
            personal.photo(ic.PhotoId("a", "b"))
        assert path.read_text() != before
        assert ic.Session.load(path) == icloud.session


def test_a_failed_sign_in_leaves_the_file(fake, tmp_path):
    path = tmp_path / "session.json"
    with ic.ICloud.open(path, endpoints=fake.endpoints) as icloud:
        fake.sign_in(icloud)
        before = path.read_bytes()
        with pytest.raises(ic.WrongPasswordError):
            icloud.sign_in("somebody.else@example.com", "wrong")
        assert path.read_bytes() == before
        icloud.photos.libraries()


def test_the_path_does_not_move_with_the_folder(fake, tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    (tmp_path / "elsewhere").mkdir()
    with ic.ICloud.open("session.json", endpoints=fake.endpoints) as icloud:
        monkeypatch.chdir(tmp_path / "elsewhere")
        fake.sign_in(icloud)
    assert (tmp_path / "session.json").exists()


def test_a_folder_that_is_not_there(tmp_path):
    with pytest.raises(FileNotFoundError):
        ic.ICloud.open(tmp_path / "nowhere" / "session.json")


def test_a_file_that_cannot_be_written(fake, tmp_path):
    folder = tmp_path / "folder"
    folder.mkdir()
    path = folder / "session.json"
    icloud = ic.ICloud.open(path, endpoints=fake.endpoints)
    challenge = icloud.sign_in(fake.account, fake.password)
    lock(path)
    try:
        # Calls still succeed, each with a warning.
        with pytest.warns(ic.SessionNotSavedWarning, match="denied") as caught:
            challenge.submit_code(fake.code)
        assert caught[0].filename == __file__
        with pytest.warns(ic.SessionNotSavedWarning):
            assert len(icloud.photos.libraries()) == 2
        with pytest.raises(ZeroDivisionError), pytest.warns(ic.SessionNotSavedWarning), icloud:
            raise ZeroDivisionError
        with pytest.raises(PermissionError):
            icloud.close()
    finally:
        unlock(path)
    icloud.close()
    assert ic.Session.load(path) == icloud.session


def test_callback(fake):
    seen = []
    threads = []

    def keep(session):
        seen.append(session)
        threads.append(threading.current_thread())
        # A callback can make calls.
        assert len(icloud.photos.libraries()) == 2

    icloud = fake.new(on_session_change=keep)
    challenge = icloud.sign_in(fake.account, fake.password)
    assert seen == []
    challenge.submit_code(fake.code)
    icloud.photos.libraries()
    assert seen == [icloud.session]
    assert threads == [threading.current_thread()]
    # The callback only runs if the session has changed.
    ic.ICloud(icloud.session, on_session_change=seen.append, endpoints=fake.endpoints).photos.libraries()
    assert len(seen) == 1


def test_a_callback_that_raises_is_called_again(fake):
    seen = []
    trouble = [OSError("mine")]

    def keep(session):
        if trouble:
            raise trouble[0]
        seen.append(session)

    icloud = fake.new(on_session_change=keep)
    challenge = icloud.sign_in(fake.account, fake.password)
    with pytest.warns(ic.SessionNotSavedWarning, match="mine"):
        challenge.submit_code(fake.code)
    # The message of another exception could contain the session.
    trouble[0] = KeyError(icloud.session.to_json())
    with pytest.warns(ic.SessionNotSavedWarning, match=r"KeyError$"):
        assert len(icloud.photos.libraries()) == 2
    # The exception that ends the block takes precedence.
    with pytest.raises(ZeroDivisionError), pytest.warns(ic.SessionNotSavedWarning), icloud:
        raise ZeroDivisionError
    with pytest.raises(KeyError) as caught:
        icloud.close()
    assert caught.value is trouble.pop()
    icloud.close()
    assert seen == [icloud.session]


def test_a_callback_that_waits_for_another_thread(fake):
    """Another thread makes calls and closes the `ICloud`, as an event loop would."""
    seen = []

    def elsewhere():
        icloud.photos.libraries()
        # Changes the session again.
        fake.ask("end-sessions")
        icloud.refresh()
        icloud.close()

    def keep(session):
        seen.append(session)
        if len(seen) == 1:
            other = threading.Thread(target=elsewhere, daemon=True)
            other.start()
            other.join(10)
            assert not other.is_alive()

    icloud = fake.new(on_session_change=keep)
    fake.sign_in(icloud)
    assert len(seen) == 2
    assert seen[0] != seen[1] == icloud.session


def test_a_folder_is_no_session_file(tmp_path):
    with pytest.raises(IsADirectoryError):
        ic.ICloud.open(f"{tmp_path}/session/")


def test_two_threads_write_at_the_same_time(fake, tmp_path):
    path = tmp_path / "session.json"
    with ic.ICloud.open(path, endpoints=fake.endpoints) as icloud:
        fake.sign_in(icloud)
        personal = icloud.photos.personal_library()
        stop, wrong = threading.Event(), []

        def look():
            while not stop.is_set():
                try:
                    ic.Session.load(path)
                    # On Windows, a file can't be opened while it is replaced, and only `load` retries.
                    if sys.platform != "win32":
                        json.loads(path.read_text())
                except Exception as error:  # noqa: BLE001
                    wrong.append(error)

        def work():
            while not stop.is_set():
                # If the session ends again during its renewal, `refresh` is needed.
                try:
                    personal.photo(ic.PhotoId("a", "b"))
                except ic.SignedOutError:
                    with contextlib.suppress(ic.SignedOutError):
                        icloud.refresh()

        readers = [threading.Thread(target=look) for _ in range(2)]
        workers = [threading.Thread(target=work) for _ in range(4)]
        for thread in readers + workers:
            thread.start()
        deadline = time.monotonic() + 30
        while fake.state["sessions"] < 10 and time.monotonic() < deadline:
            fake.ask("end-sessions")
        stop.set()
        for thread in readers + workers:
            thread.join()
        assert wrong == []
        assert fake.state["sessions"] >= 10
        assert ic.Session.load(path) == icloud.session
        assert os.listdir(tmp_path) == ["session.json"]
