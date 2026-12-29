"""Ctrl-C, threads, closing, forking, and interpreter shutdown."""

import asyncio
import io
import os
import signal
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor

import pytest

from pileus import ClosedError

from .conftest import interrupt

BIG = os.urandom(1024) * 1000
# On Windows, only two signals can be sent to another process.
OTHER = "SIGBREAK" if sys.platform == "win32" else "SIGUSR1"
needs_fork = pytest.mark.skipif(not hasattr(os, "fork"), reason="there is no fork here")


def finish(process, seconds=10):
    try:
        out, error = process.communicate(timeout=seconds)
    except BaseException:
        process.kill()
        raise
    return process.returncode, out.split("\n")[:-1], error


CALLS = {
    "records/lookup": "personal.photo(PhotoId('a', 'b'))",
    "download": "personal.download(PhotoId('a.JPG', 'm-a.JPG'), 'here')",
    "bytes": "personal.upload(b'a' * 3_000_000, filename='b.JPG')",
    "uploadStatus": "personal.upload(b'a', filename='b.JPG')",
    "records/modify": "personal.delete([PhotoId('a.JPG', 'm-a.JPG')])",
    "signin/complete": "icloud.sign_in('someone@example.com', 'correct horse')",
}


@pytest.mark.parametrize("operation", CALLS)
def test_ctrl_c(fake, program, tmp_path, operation):
    fake.photo("a.JPG", BIG)
    before = fake.count(operation)
    fake.stall(operation)
    process = program(f"""
        try:
            {CALLS[operation]}
        except KeyboardInterrupt:
            say("stopped", time.monotonic(), os.listdir())
        say(len(icloud.photos.libraries()))
    """)
    fake.wait_for(operation, before + 1)
    start = time.monotonic()
    interrupt(process)
    code, (stopped, libraries), error = finish(process)
    assert (code, error, libraries) == (0, "", "2")
    word, when, left = stopped.split(maxsplit=2)
    assert (word, left) == ("stopped", "[]")
    assert float(when) - start < 0.5


@pytest.mark.parametrize("sink", ["'here'", "open(os.devnull, 'wb')"])
def test_ctrl_c_in_the_middle_of_a_download(fake, program, sink):
    fake.photo("a.JPG", BIG)
    fake.switch(download_fault="stalls")
    process = program(f"""
        try:
            personal.download(PhotoId("a.JPG", "m-a.JPG"), {sink}, progress=lambda done, total: done and say("some"))
        except KeyboardInterrupt:
            say("stopped", os.listdir())
    """)
    assert process.stdout.readline() == "some\n"
    interrupt(process)
    code, out, error = finish(process)
    assert (code, error, out[-1]) == (0, "", "stopped []")


def test_other_signals(fake, program):
    """A signal handler can return or make calls without ending the current call."""
    fake.photo("a.JPG", BIG)
    fake.switch(download_fault={"slow": 50})
    process = program(f"""
        def handler(*_): say("handler", len(icloud.photos.libraries()))
        signal.signal(signal.{OTHER}, handler)
        ready = False
        say(personal.read(PhotoId("a.JPG", "m-a.JPG"))[:0], "done")
    """)
    fake.wait_for("download")
    process.send_signal(signal.CTRL_BREAK_EVENT if sys.platform == "win32" else signal.SIGUSR1)
    assert finish(process) == (0, ["handler 2", "b'' done"], "")


def test_several_threads(fake, personal):
    ids = [fake.photo(f"{n}.JPG", bytes([n]) * 300_000) for n in range(12)]
    fake.switch(change_ms=5)
    counted = 0

    def work(n):
        assert personal.read(ids[n]) == bytes([n]) * 300_000
        new = personal.upload(io.BytesIO(bytes([n]) * 400_000), filename=f"new{n}.JPG").photo_id
        personal.attach_raw(new, b"raw" * 1000, filename="a.DNG", width=1, height=1)
        personal.set_favorite([new])
        return personal.photo(new)

    with ThreadPoolExecutor(8) as pool:
        futures = [pool.submit(work, n) for n in range(12)]
        while not all(future.done() for future in futures):
            counted += 1  # Proves that the GIL is released.
        photos = [future.result() for future in futures]
    assert counted > 1000
    assert all(photo.is_favorite and photo.raw.size == 3000 for photo in photos)
    # Changes of one `ICloud` run one at a time.
    assert fake.state["clashes"] == 0


def test_close_ends_the_calls_of_other_threads(fake, icloud, personal, tmp_path):
    photo_id = fake.photo("a.JPG", BIG)
    fake.switch(download_fault="stalls")
    started = threading.Barrier(4)
    calls = [
        lambda: personal.download(photo_id, tmp_path / "a", progress=lambda done, _: done and started.wait(5)),
        lambda: personal.read(photo_id),
        lambda: personal.upload(BIG, filename="b.JPG"),
    ]
    fake.stall("bytes")
    results = []

    def work(call):
        try:
            results.append(call())
        except Exception as error:  # noqa: BLE001
            results.append(error)

    calls[0] = lambda: personal.download(photo_id, tmp_path / "a")
    threads = [threading.Thread(target=work, args=(call,)) for call in calls]
    for thread in threads:
        thread.start()
    fake.wait_for("download", 2)
    fake.wait_for("bytes")
    start = time.monotonic()
    icloud.close()
    for thread in threads:
        thread.join(5)
    assert time.monotonic() - start < 1
    assert [type(result) for result in results] == [ClosedError] * 3
    assert "closed" in str(results[0])
    assert os.listdir(tmp_path) == []


def test_use_after_close(fake, icloud, personal, shared):
    photo_id = fake.photo("a.JPG")
    pages = personal.changes()
    photos = icloud.photos
    fake.switch(always_second_factor=True)
    challenge = icloud.sign_in(fake.account, fake.password)
    session = icloud.session
    icloud.close()
    icloud.close()
    asked = len(fake.state["requests"])
    for call in (
        icloud.refresh, icloud.web_access, photos.libraries, photos.personal_library, photos.shared_library,
        lambda: icloud.sign_in(fake.account, fake.password), challenge.request_code, icloud.__enter__,
        lambda: challenge.submit_code(fake.code), lambda: next(pages), lambda: personal.photo(photo_id),
        lambda: personal.upload(b"a", filename="b.JPG"), lambda: personal.read(photo_id),
        lambda: personal.move([photo_id], to=shared), lambda: personal.delete([photo_id]),
    ):  # fmt: skip
        with pytest.raises(ClosedError):
            call()
    assert len(fake.state["requests"]) == asked
    # Local values remain available.
    assert icloud.session == session
    assert icloud.apple_account == fake.account
    assert personal.id == "PrimarySync"


@needs_fork
def test_fork(fake, program):
    """Forks while threads of the parent are transferring files."""
    fake.photo("a.JPG", BIG)
    fake.switch(download_fault={"slow": 20})
    process = program(
        """
        import gc
        warnings.simplefilter("ignore")
        photo = PhotoId("a.JPG", "m-a.JPG")
        challenge_free, shared = icloud.photos, icloud.photos.shared_library()
        busy = [threading.Thread(target=personal.read, args=(photo,)) for _ in range(3)]
        for thread in busy: thread.start()
        time.sleep(0.1)
        for _ in range(5):
            child = os.fork()
            if child == 0:
                calls = [lambda: personal.photo(photo), lambda: personal.id, lambda: icloud.session, icloud.refresh,
                         lambda: icloud.sign_in("a", "b"), shared.__hash__, lambda: personal == shared,
                         icloud.photos.libraries, icloud.__enter__]
                for call in calls:
                    try: call()
                    except RuntimeError as error: assert "fork" in str(error), error
                    else: raise AssertionError(call)
                icloud.close()
                endpoints = ENDPOINTS
                with ICloud(Session.load(PATH), endpoints=endpoints) as own:
                    assert own.photos.personal_library().photo(photo).id == photo
                del personal, shared, icloud, calls, call, challenge_free
                gc.collect()
                sys.exit(7)
            ended = os.waitpid(child, 0)[1]
            say(os.waitstatus_to_exitcode(ended))
        for thread in busy: thread.join()
        say(personal.photo(photo).id == photo)
    """.replace("ENDPOINTS", repr(fake.endpoints)).replace("PATH", "os.path.join('..', 'program.json')")
    )
    assert finish(process, 20) == (0, ["7"] * 5 + ["True"], "")


@needs_fork
def test_a_forked_child_stores_no_session(fake, program):
    """The child must not save the parent's unsaved session."""
    process = program(
        """
        import urllib.request
        warnings.simplefilter("ignore")
        calls = []
        def keep(session):
            calls.append(session)
            raise OSError
        own = ICloud(icloud.session, on_session_change=keep, endpoints=ENDPOINTS)
        urllib.request.urlopen("CONTROL/end-sessions", b"").close()
        own.photos.libraries()
        before = len(calls)
        child = os.fork()
        if child == 0:
            own.close()
            os._exit(len(calls) - before)
        say(before > 0, os.waitstatus_to_exitcode(os.waitpid(child, 0)[1]))
        try: own.close()
        except OSError: say(len(calls) - before)
    """.replace("ENDPOINTS", repr(fake.endpoints)).replace("CONTROL", fake.control.geturl())
    )
    assert finish(process, 20) == (0, ["True 0", "1"], "")


@needs_fork
def test_fork_in_a_callback(fake, program):
    """A child that continues a download of its parent must not touch the parent's file."""
    fake.photo("a.JPG", BIG)
    process = program(
        """
        warnings.simplefilter("ignore")
        parent, children = os.getpid(), []
        def progress(done, total):
            if done and not children:
                children.append(os.fork())
                if children[0]: os.waitpid(children[0], 0)
        try: personal.download(PhotoId("a.JPG", "m-a.JPG"), "a", progress=progress)
        except RuntimeError as error:
            assert os.getpid() != parent and "fork" in str(error), error
            os._exit(0)
        say(os.listdir())
        say(os.path.getsize("a"))
    """
    )
    assert finish(process, 20) == (0, ["['a']", str(len(BIG))], "")


@pytest.mark.parametrize("daemon", [True, False])
def test_the_end_of_the_interpreter(fake, program, daemon):
    fake.photo("a.JPG", BIG)
    fake.switch(download_fault="stalls")
    # A crash while daemon threads end doesn't happen every time.
    count = 10 if daemon else 1
    fake.stall("records/lookup", count)
    code = f"""
        def work(call):
            try: call()
            except RuntimeError: pass
        photo = PhotoId("a.JPG", "m-a.JPG")
        calls = [lambda: personal.photo(photo), lambda: personal.download(photo, "a"), lambda: personal.read(photo)]
        for call in calls: threading.Thread(target=work, args=(call,), daemon={daemon}).start()
        time.sleep(0.5)
        # Python waits for non-daemon threads, so their calls must be ended.
        if not {daemon}: icloud.close()
        say("end")
    """
    start = time.monotonic()
    processes = [program(code) for _ in range(count)]
    assert [finish(process) for process in processes] == [(0, ["end"], "")] * count
    assert time.monotonic() - start < 10


def test_asyncio(fake, icloud, personal, tmp_path):
    photo_id = fake.photo("a.JPG", BIG)

    async def main():
        looked = asyncio.to_thread(personal.photo, photo_id)
        fetched = asyncio.to_thread(personal.download, photo_id, tmp_path / "a")
        return await asyncio.gather(looked, fetched)

    photo, info = asyncio.run(main())
    assert photo.original == info


@pytest.mark.skipif(sys.platform == "win32", reason="Windows has no such limit")
def test_a_full_disk(fake, program):
    """Simulates a full disk with a file size limit."""
    fake.photo("a.JPG", BIG)
    process = program("""
        import resource
        photo = PhotoId("a.JPG", "m-a.JPG")
        with open("here", "w") as file: file.write("old")
        session = icloud.session
        session.save("session")
        before = open("session").read()
        limit = resource.getrlimit(resource.RLIMIT_FSIZE)[1]
        for size, call in ((300_000, lambda: personal.download(photo, "here", overwrite=True)),
                           (100, lambda: session.save("session"))):
            resource.setrlimit(resource.RLIMIT_FSIZE, (size, limit))
            try: call()
            except OSError as error: say(error.errno == __import__("errno").EFBIG)
        say(open("here").read(), open("session").read() == before, sorted(os.listdir()))
    """)
    code, out, error = finish(process)
    assert (code, out) == (0, ["True", "True", "old True ['here', 'session']"]), error
