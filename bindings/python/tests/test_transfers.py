"""Uploads and downloads."""

import array
import contextlib
import io
import mmap
import os
import struct
import sys
import threading
import time
from datetime import UTC, datetime, timedelta, timezone
from zoneinfo import ZoneInfo

import pytest

import pileus as ic

from .conftest import lock

BIG = os.urandom(1024) * 3000  # about 3 MB


class Reader:
    """A source with only `read`, which returns pieces of odd sizes."""

    def __init__(self, data, piece=100_000):
        self.data, self.piece, self.threads = io.BytesIO(data), piece, set()

    def read(self, size, /):
        self.threads.add(threading.get_ident())
        return self.data.read(min(size, self.piece))


def test_upload_from_a_path(fake, personal, tmp_path):
    path = tmp_path / "a.JPG"
    path.write_bytes(BIG)
    os.utime(path, ns=(0, 1_700_000_000_123_456_789))
    result = personal.upload(path)
    assert result == ic.UploadResult(photo_id=ic.PhotoId("a.JPG", "m-a.JPG"), created=True)
    assert fake.file("a.JPG") == BIG
    (upload,) = fake.state["uploads"]
    assert upload["filename"] == "a.JPG"
    assert upload["modified_ms"] == 1_700_000_000_123
    here = datetime.fromtimestamp(1_700_000_000, UTC).astimezone().utcoffset()
    assert upload["time_zone_offset"] == -here // timedelta(minutes=1)
    assert personal.upload(str(path)) == ic.UploadResult(photo_id=result.photo_id, created=False)
    assert personal.upload(BIG, filename="other.JPG") == ic.UploadResult(photo_id=result.photo_id, created=False)


def test_a_file_whose_photo_has_moved_becomes_a_second_photo(fake, personal, shared):
    first = personal.upload(BIG, filename="a.JPG").photo_id
    personal.move([first], to=shared)
    second = personal.upload(BIG, filename="a.JPG")
    assert second.created
    assert second.photo_id != first
    assert first in shared.photos([first])


@pytest.mark.parametrize(
    "make",
    [
        bytes,
        bytearray,
        memoryview,
        lambda data: memoryview(data + b"x")[:-1],
        lambda data: array.array("H", data),
        io.BytesIO,
        lambda data: io.BufferedReader(io.BytesIO(data)),
    ],
)
def test_upload_from_memory(fake, personal, make):
    assert personal.upload(make(BIG), filename="b.JPG").created
    assert fake.file("b.JPG") == BIG


def test_upload_from_a_map(fake, personal, tmp_path):
    (tmp_path / "x").write_bytes(BIG)
    with (tmp_path / "x").open("rb") as file, mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_READ) as data:
        personal.upload(data, filename="b.JPG")
    assert fake.file("b.JPG") == BIG


@pytest.mark.parametrize("buffering", [-1, 0])
def test_upload_from_a_file(fake, personal, tmp_path, buffering):
    (tmp_path / "x").write_bytes(b"skip" + BIG)
    with (tmp_path / "x").open("rb", buffering=buffering) as file:
        file.seek(4)
        personal.upload(file, filename="b.JPG")
        assert not file.closed
    assert fake.file("b.JPG") == BIG


def test_upload_from_a_reader(fake, personal):
    reader = Reader(BIG)
    with pytest.raises(ValueError, match="size"):
        personal.upload(reader, filename="b.JPG")
    personal.upload(reader, filename="b.JPG", size=len(BIG))
    assert fake.file("b.JPG") == BIG
    assert reader.threads == {threading.get_ident()}


def test_upload_from_a_pipe(fake, personal):
    ours, theirs = os.pipe()

    def write():
        with open(theirs, "wb") as pipe:
            pipe.write(BIG)

    thread = threading.Thread(target=write)
    thread.start()
    with open(ours, "rb") as pipe:
        with pytest.raises(ValueError, match="size"):
            personal.upload(pipe, filename="b.JPG")
        personal.upload(pipe, filename="b.JPG", size=len(BIG))
    thread.join()
    assert fake.file("b.JPG") == BIG


def test_a_reader_that_gives_other_buffers(fake, personal):
    class Odd(Reader):
        def read(self, size, /):
            return memoryview(bytearray(super().read(size)))

    personal.upload(Odd(BIG), filename="b.JPG", size=len(BIG))
    assert fake.file("b.JPG") == BIG


@pytest.mark.parametrize("size", [len(BIG) - 1, len(BIG) + 1, 1, 10**12])
def test_a_source_of_another_size(fake, personal, tmp_path, size):
    (tmp_path / "b.JPG").write_bytes(BIG)
    for source in (BIG, Reader(BIG), tmp_path / "b.JPG"):
        with pytest.raises(ValueError, match=r"longer|ended after"):
            personal.upload(source, filename="b.JPG", size=size)
    assert fake.photos() == []


@pytest.mark.parametrize("trouble", [OSError(5, "mine"), KeyError("mine"), KeyboardInterrupt(), StopIteration()])
def test_a_source_that_raises(fake, personal, trouble):
    class Broken(Reader):
        def read(self, size, /):
            if self.data.tell() > 500_000:
                raise trouble
            return super().read(size)

    with pytest.raises(type(trouble)) as caught:
        personal.upload(Broken(BIG), filename="b.JPG", size=len(BIG))
    assert caught.value is trouble
    # The traceback includes the line that raised.
    assert caught.traceback[-1].name == "read"
    assert fake.photos() == []
    assert personal.upload(BIG, filename="b.JPG").created


@pytest.mark.parametrize("trouble", ["progress", "refused", "lost", "processing"])
def test_a_file_object_can_be_sent_again(fake, personal, tmp_path, trouble):
    """Repeating the call must not upload only the rest of the file."""
    (tmp_path / "x").write_bytes(b"skip" + BIG)

    def stop(done, total):
        if done:
            raise LookupError

    with (tmp_path / "x").open("rb") as file:
        file.seek(4)
        if trouble == "refused":
            fake.fail("putAsset", 503)
        elif trouble == "lost":
            fake.lose("putAsset")
        elif trouble == "processing":
            fake.switch(processing_steps=10_000)
        with pytest.raises((ic.TemporaryError, LookupError)):
            personal.upload(file, filename="b.JPG", wait=0.05, progress=stop if trouble == "progress" else None)
        assert file.tell() == 4
        fake.switch(processing_steps=0)
        photo_id = personal.upload(file, filename="b.JPG").photo_id
        assert fake.photos() == ["b.JPG"]
        assert fake.file("b.JPG") == BIG

        file.seek(4)
        if trouble != "processing":
            fake.fail("bytes", 503)
            with pytest.raises((ic.TemporaryError, LookupError)):
                personal.attach_raw(photo_id, file, filename="b.DNG", width=2, height=1)
        personal.attach_raw(photo_id, file, filename="b.DNG", width=2, height=1)
        assert fake.file("b.JPG", "raw") == BIG
        assert file.read() == b""


def test_what_cannot_go_back(fake, personal):
    """A second call has too few bytes left and must fail."""
    reader = Reader(BIG)
    fake.fail("putAsset", 503)
    with pytest.raises(ic.BusyError):
        personal.upload(reader, filename="b.JPG", size=len(BIG))
    with pytest.raises(ValueError, match="ended after"):
        personal.upload(reader, filename="b.JPG", size=len(BIG))
    # The first error is reported even if the source was closed.
    file = io.BytesIO(BIG)
    with pytest.raises(LookupError):
        personal.upload(file, filename="b.JPG", progress=lambda *_: (file.close(), {}["stop"]))
    assert fake.photos() == []


def test_wrong_sources(fake, personal, tmp_path):
    with pytest.raises(FileNotFoundError) as caught:
        personal.upload(tmp_path / "nothing.JPG")
    assert caught.value.filename == str(tmp_path / "nothing.JPG")
    # Windows reports a folder as "permission denied".
    with pytest.raises((IsADirectoryError, PermissionError)):
        personal.upload(tmp_path)
    for wrong in (None, 5, ["a"], object()):
        with pytest.raises(TypeError, match="source"):
            personal.upload(wrong, filename="b.JPG")
    with pytest.raises(TypeError, match="binary"):
        personal.upload(io.StringIO("text"), filename="b.JPG", size=4)

    class NotYet:
        def read(self, size, /):
            return None

    with pytest.raises(BlockingIOError):
        personal.upload(NotYet(), filename="b.JPG", size=4)
    for source, options in [
        (b"a", {}),
        (b"", {"filename": "b.JPG"}),
        (b"a", {"filename": ""}),
        (b"a", {"filename": "a/b.JPG"}),
        (b"a", {"filename": "b\0.JPG"}),
        (b"a", {"filename": "b\udcff.JPG"}),
        (b"a", {"filename": "b.JPG", "size": -1}),
        (b"a", {"filename": "b.JPG", "size": 2**70}),
        (b"a", {"filename": "b.JPG", "wait": -1}),
        (b"a", {"filename": "b.JPG", "wait": float("nan")}),
        (b"a", {"filename": "b.JPG", "modified_at": datetime(2026, 1, 1)}),  # noqa: DTZ001
    ]:
        with pytest.raises(ValueError):
            personal.upload(source, **options)
    assert fake.count("putAsset") == 0


def test_only_the_personal_library_takes_files(shared):
    reader = Reader(b"a")
    with pytest.raises(ValueError, match="personal"):
        shared.upload(reader, filename="b.JPG", size=1)
    assert reader.threads == set()


@pytest.mark.parametrize(
    ("options", "milliseconds", "offset", "name"),
    [
        (
            {"modified_at": datetime(2026, 7, 1, 12, 0, 0, 123456, ZoneInfo("Asia/Kolkata"))},
            1_782_887_400_123, -330, "Asia/Kolkata",
        ),
        (
            {"modified_at": datetime(2026, 1, 1, 4, 0, tzinfo=UTC), "time_zone": ZoneInfo("Europe/Berlin")},
            1_767_240_000_000, -60, "Europe/Berlin",
        ),
        ({"modified_at": datetime(1960, 1, 1, tzinfo=timezone(-timedelta(hours=3)))}, -315_608_400_000, 180, None),
        ({"modified_at": datetime(9999, 1, 1, tzinfo=UTC)}, 253_370_764_800_000, 0, None),
    ],
)  # fmt: skip
def test_when_and_where(fake, personal, options, milliseconds, offset, name):
    personal.upload(b"a", filename="b.JPG", **options)
    (upload,) = fake.state["uploads"]
    assert (upload["modified_ms"], upload["time_zone_offset"]) == (milliseconds, offset)
    assert name is None or upload["time_zone"] == name


def test_now_and_there(fake, personal):
    personal.upload(b"a", filename="b.JPG", time_zone=ZoneInfo("Asia/Tokyo"))
    (upload,) = fake.state["uploads"]
    assert abs(upload["modified_ms"] / 1000 - time.time()) < 20
    assert (upload["time_zone_offset"], upload["time_zone"]) == (-540, "Asia/Tokyo")
    # A minimal time zone file: a header with the counts, and one zone.
    nameless = ZoneInfo.from_file(
        io.BytesIO(b"TZif" + bytes(16) + struct.pack(">6l", 0, 0, 0, 0, 1, 4) + bytes(6) + b"UTC\0")
    )
    with pytest.raises(ValueError, match="name"):
        personal.upload(b"a", filename="b.JPG", time_zone=nameless)
    with pytest.raises(ValueError, match="range"):
        personal.upload(
            b"a", filename="b", modified_at=datetime.min.replace(tzinfo=UTC), time_zone=ZoneInfo("America/New_York")
        )


def test_apple_needs_time_for_a_photo(fake, personal):
    fake.switch(processing_steps=2)
    assert personal.upload(b"a", filename="a.JPG").created
    fake.switch(processing_steps=10_000)
    with pytest.raises(ic.ProcessingTimeoutError) as caught:
        personal.upload(b"b", filename="b.JPG", wait=0.05)
    assert caught.value.photo_id == ic.PhotoId("b.JPG", "m-b.JPG")
    assert isinstance(caught.value, ic.TemporaryError)
    asked = fake.count("uploadStatus")
    assert personal.upload(b"c", filename="c.JPG", wait=0).created
    assert fake.count("uploadStatus") == asked
    photo_id = ic.PhotoId("c.JPG", "m-c.JPG")
    assert personal.photo(photo_id) is None
    fake.switch(processing_steps=0)
    assert personal.photo(photo_id).filename == "c.JPG"
    fake.switch(processing_steps=0, processing_error=404)
    with pytest.raises(ic.ProcessingFailedError):
        personal.upload(b"d", filename="d.JPG")


def test_progress_of_an_upload(fake, personal):
    seen, threads = [], set()

    def progress(done, total):
        seen.append((done, total))
        threads.add(threading.get_ident())

    fake.switch(upload_ms=350)
    personal.upload(BIG, filename="b.JPG", progress=progress)
    # Also called without progress, so that it can always cancel.
    assert len(seen) > 3
    assert seen == sorted(seen)
    assert seen[-1] == (len(BIG), len(BIG))
    assert threads == {threading.get_ident()}


@pytest.mark.parametrize("where", ["upload", "attach_raw", "download", "write"])
def test_progress_that_raises(fake, personal, tmp_path, where):
    photo_id = fake.photo("a.JPG", BIG)
    fake.switch(upload_ms=500, download_fault={"slow": 50})
    trouble = LookupError("stop")

    def progress(done, total):
        if done:
            raise trouble

    with pytest.raises(LookupError) as caught:
        if where == "upload":
            personal.upload(BIG, filename="b.JPG", progress=progress)
        elif where == "attach_raw":
            personal.attach_raw(photo_id, BIG, filename="a.DNG", width=1, height=1, progress=progress)
        elif where == "download":
            personal.download(photo_id, tmp_path / "a", progress=progress)
        else:
            personal.download(photo_id, io.BytesIO(), progress=progress)
    assert caught.value is trouble
    assert caught.traceback[-1].name == "progress"
    assert os.listdir(tmp_path) == []
    assert fake.photos() == ["a.JPG"]
    assert fake.file("a.JPG", "raw") is None


def test_a_callback_can_make_calls(fake, personal):
    photo_id = fake.photo("a.JPG")
    looked = []
    personal.upload(BIG, filename="b.JPG", progress=lambda *_: looked.append(personal.photo(photo_id).id))
    assert set(looked) == {photo_id}


def test_attach_raw(fake, personal, tmp_path):
    photo_id = fake.photo("a.JPG")
    path = tmp_path / "a.DNG"
    path.write_bytes(BIG)
    personal.attach_raw(photo_id, path, width=6000, height=4000)
    assert fake.file("a.JPG", "raw") == BIG
    raw = personal.photo(photo_id).raw
    assert raw == ic.FileInfo(
        type_id="com.adobe.raw-image", size=len(BIG), fingerprint=ic.fingerprint(path), dimensions=(6000, 4000)
    )
    assert raw.extension == "dng"
    # Attaching the same RAW again uploads nothing.
    sent = fake.count("bytes")
    personal.attach_raw(photo_id, path, width=6000, height=4000)
    personal.attach_raw(photo_id, BIG, filename="A.dng", width=6000, height=4000)
    with path.open("rb") as file:
        personal.attach_raw(photo_id, file, filename="A.dng", width=6000, height=4000)
    assert fake.count("bytes") == sent
    # A source that can only be read once must be uploaded to compare it.
    personal.attach_raw(photo_id, Reader(BIG), size=len(BIG), type_id="com.adobe.raw-image", width=6000, height=4000)
    assert fake.count("bytes") == sent + 1
    # Not a fixed byte: BIG is random, and could begin with it.
    other = bytes([BIG[0] ^ 1]) + BIG[1:]
    for source in (other, io.BytesIO(other), b"short"):
        with pytest.raises(ic.AlreadyExistsError):
            personal.attach_raw(photo_id, source, filename="a.DNG", width=6000, height=4000)
    assert fake.file("a.JPG", "raw") == BIG


def test_wrong_raws(fake, personal, tmp_path):
    photo_id = fake.photo("a.JPG")
    size = {"width": 1, "height": 1}
    for options in ({"filename": "a.JPG"}, {}, {"filename": "DNG"}):
        with pytest.raises(ValueError, match="RAW"):
            personal.attach_raw(photo_id, b"a", **size, **options)
    for width, height in ((0, 1), (1, -1), (2**32, 1)):
        with pytest.raises(ValueError, match="pixels"):
            personal.attach_raw(photo_id, b"a", filename="a.DNG", width=width, height=height)
    with pytest.raises(ic.NotFoundError):
        personal.attach_raw(ic.PhotoId("x", "m-x"), b"a", filename="a.DNG", **size)
    with pytest.raises(FileNotFoundError):
        personal.attach_raw(photo_id, tmp_path / "a.DNG", **size)


def test_a_file_that_changes_on_its_way(fake, personal, tmp_path):
    photo_id = fake.photo("a.JPG")
    path = tmp_path / "a.DNG"
    path.write_bytes(BIG)

    def progress(done, total):
        with path.open("r+b") as file:
            file.seek(-1, os.SEEK_END)
            file.write(bytes([BIG[-1] ^ 1]))  # BIG is random, so a fixed byte could be the same

    with pytest.raises(ValueError, match="expected fingerprint"):
        personal.attach_raw(photo_id, path, width=1, height=1, progress=progress)
    assert fake.file("a.JPG", "raw") is None


def test_copy_raw(fake, personal):
    photo_id, raw_id = fake.photo("a.JPG"), fake.photo("a.DNG", BIG)
    assert personal.copy_raw(raw_id, to=photo_id) is None
    assert fake.file("a.JPG", "raw") == BIG
    assert "a.DNG" in fake.photos()
    with pytest.raises(ValueError, match="RAW"):
        personal.copy_raw(photo_id, to=raw_id)


def test_download(fake, personal, tmp_path):
    photo_id = fake.photo("a.JPG", BIG)
    fake.photo("a.JPG", b"the raw", file="raw")
    seen = []
    info = personal.download(photo_id, tmp_path / "a", progress=lambda *how_far: seen.append(how_far))
    assert info == ic.FileInfo(
        type_id="public.jpeg", size=len(BIG), fingerprint=ic.fingerprint(BIG), dimensions=(6000, 4000)
    )
    assert info.extension == "jpg"
    assert (tmp_path / "a").read_bytes() == BIG
    assert seen[0] == (0, len(BIG))
    assert seen[-1] == (len(BIG), len(BIG))
    assert personal.download(photo_id, str(tmp_path / "raw"), file=ic.PhotoFile.RAW).size == 7
    assert personal.read(photo_id, file=ic.PhotoFile.RAW) == b"the raw"
    assert personal.read(photo_id) == BIG
    assert sorted(os.listdir(tmp_path)) == ["a", "raw"]
    # With the default permissions of new files.
    (tmp_path / "other").touch()
    assert (tmp_path / "a").stat().st_mode == (tmp_path / "other").stat().st_mode
    for wrong_id, file in ((photo_id, ic.PhotoFile.EDITED), (ic.PhotoId("x", "m-x"), ic.PhotoFile.ORIGINAL)):
        with pytest.raises(ic.NotFoundError):
            personal.download(wrong_id, tmp_path / "b", file=file)
    with pytest.raises(ValueError):
        personal.read(photo_id, file="nothing")
    assert sorted(os.listdir(tmp_path)) == ["a", "other", "raw"]


def test_a_name_that_is_taken(fake, personal, tmp_path):
    photo_id = fake.photo("a.JPG", b"new")
    path = tmp_path / "a"
    path.write_bytes(b"old")
    asked = fake.count("records/lookup")
    with pytest.raises(FileExistsError) as caught:
        personal.download(photo_id, path)
    assert caught.value.filename == str(path)
    assert fake.count("records/lookup") == asked
    assert path.read_bytes() == b"old"
    personal.download(photo_id, path, overwrite=True)
    assert path.read_bytes() == b"new"
    # A broken link counts as an existing file.
    (tmp_path / "link").symlink_to(tmp_path / "nowhere")
    with pytest.raises(FileExistsError):
        personal.download(photo_id, tmp_path / "link")
    for overwrite in (False, True):
        with pytest.raises(IsADirectoryError):
            personal.download(photo_id, tmp_path, overwrite=overwrite)


def test_a_name_that_is_taken_meanwhile(fake, personal, tmp_path):
    photo_id = fake.photo("a.JPG", b"new")
    path = tmp_path / "a"
    with pytest.raises(FileExistsError) as caught:
        personal.download(photo_id, path, progress=lambda *_: path.write_bytes(b"old"))
    assert (caught.value.errno, caught.value.filename) == (17, str(path))
    assert path.read_bytes() == b"old"
    assert os.listdir(tmp_path) == ["a"]


def test_a_folder_that_cannot_be_used(fake, personal, tmp_path):
    photo_id = fake.photo("a.JPG")
    with pytest.raises(FileNotFoundError) as caught:
        personal.download(photo_id, tmp_path / "nowhere" / "a")
    assert caught.value.filename == str(tmp_path / "nowhere" / "a")
    assert "os error" not in str(caught.value)
    (tmp_path / "closed").mkdir()
    lock(tmp_path / "closed" / "a")
    with pytest.raises((PermissionError, IsADirectoryError)):
        personal.download(photo_id, tmp_path / "closed" / "a")
    with pytest.raises(ValueError, match="null"):
        personal.download(photo_id, "a\0b")


def test_download_beside_the_program(fake, personal, tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    personal.download(fake.photo("a.JPG"), "a")
    assert os.listdir(tmp_path) == ["a"]


@pytest.mark.parametrize("fault", ["ends_early", "short", "other_bytes", "stalls"])
def test_a_download_that_fails(fake, icloud, tmp_path, fault):
    photo_id = fake.photo("a.JPG", BIG)
    fake.switch(download_fault=fault)
    with fake.new(session=icloud.session, timeout=0.5) as impatient:
        personal = impatient.photos.personal_library()
        error = ic.UnreachableError if fault == "stalls" else ic.TransferError
        with pytest.raises(error):
            personal.download(photo_id, tmp_path / "a")
        with pytest.raises(error):
            personal.read(photo_id)
    assert os.listdir(tmp_path) == []


@pytest.mark.parametrize("buffering", [-1, 0])
def test_download_into_a_file(fake, personal, tmp_path, buffering):
    photo_id = fake.photo("a.JPG", BIG)
    with (tmp_path / "a").open("wb", buffering=buffering) as file:
        file.write(b"before")
        personal.download(photo_id, file)
        assert not file.closed
    assert (tmp_path / "a").read_bytes() == b"before" + BIG


def test_files_that_take_less_than_all(fake, personal):
    class Slow(io.RawIOBase):
        def __init__(self):
            self.data, self.threads = bytearray(), set()

        def writable(self):
            return True

        def write(self, data, /):
            self.threads.add(threading.get_ident())
            self.data += data[:50_000]
            return min(len(data), 50_000)

    file = Slow()
    personal.download(fake.photo("a.JPG", BIG), file)
    assert file.data == BIG
    assert file.threads == {threading.get_ident()}

    class Full(Slow):
        def write(self, data, /):
            return None

    with pytest.raises(BlockingIOError):
        personal.download(fake.photo("a.JPG", BIG), Full())


@pytest.mark.parametrize("answer", [None, True, "all of it"])
def test_files_that_do_not_say_how_much_they_took(fake, personal, answer):
    class Taking:
        data = b""

        def write(self, data, /):
            self.data += data
            return answer

    file = Taking()
    personal.download(fake.photo("a.JPG", BIG), file)
    assert file.data == BIG


def test_other_files_that_take_less_than_all(fake, personal):
    """An unbuffered target on a nearly full disk, which writes less than requested."""

    class Wrapped:
        def __init__(self, room):
            self.data, self.room = bytearray(), room

        def write(self, data, /):
            taken = min(len(data), 50_000, self.room - len(self.data))
            self.data += data[:taken]
            return taken

    photo_id = fake.photo("a.JPG", BIG)
    file = Wrapped(len(BIG))
    personal.download(photo_id, file)
    assert file.data == BIG
    with pytest.raises(OSError, match="accepts no more data"):
        personal.download(photo_id, Wrapped(len(BIG) - 10))


def test_a_target_that_raises(fake, personal, tmp_path):
    photo_id = fake.photo("a.JPG", BIG)
    trouble = OSError(28, "mine")

    class Broken:
        def write(self, data, /):
            assert type(data) is bytes
            raise trouble

    with pytest.raises(OSError, match="mine") as caught:
        personal.download(photo_id, Broken())
    assert caught.value is trouble
    for wrong in (None, 5, b"path", io.StringIO()):
        with pytest.raises(TypeError):
            personal.download(photo_id, wrong)


def test_a_folder_is_no_target(fake, personal, tmp_path):
    photo_id = fake.photo("a.JPG")
    for path in (tmp_path, f"{tmp_path}/new/", "."):
        with pytest.raises(IsADirectoryError):
            personal.download(photo_id, path, overwrite=True)
    assert os.listdir(tmp_path) == []


@pytest.mark.skipif(not hasattr(os, "mkfifo"), reason="there are no such pipes here")
def test_a_named_pipe(fake, personal, tmp_path):
    photo_id = fake.photo("a.JPG")
    pipe = tmp_path / "a.DNG"
    os.mkfifo(pipe)

    def fill():
        # The check opens and closes the pipe without reading.
        with contextlib.suppress(BrokenPipeError):
            pipe.write_bytes(b"r" * 1000)

    def attach(**more):
        thread = threading.Thread(target=fill)
        thread.start()
        try:
            personal.attach_raw(photo_id, pipe, width=2, height=1, **more)
        finally:
            thread.join(10)

    with pytest.raises(ValueError, match="size"):
        attach()
    attach(size=1000)
    assert fake.file("a.JPG", "raw") == b"r" * 1000


def test_a_time_zone_without_a_name(personal):
    with pytest.raises(TypeError, match="ZoneInfo"):
        personal.upload(b"a", filename="a.JPG", time_zone=UTC)


@pytest.mark.skipif(sys.platform != "linux", reason="looks into /proc")
def test_files_are_not_loaded_into_memory(program):
    """Memory use stays low with a file of 256 MB."""
    code = """
        import resource
        def used(): return int(open("/proc/self/statm").read().split()[1]) * resource.getpagesize()
        size = 256 * 1024 * 1024
        with open("a.JPG", "wb") as file: file.truncate(size)
        before, most = used(), 0
        def progress(done, total):
            global most
            most = max(most, used())
        photo = personal.upload("a.JPG", progress=progress).photo_id
        personal.download(photo, "b.JPG", progress=progress)
        assert os.path.getsize("b.JPG") == size
        say((most - before) // 2**20)
    """
    out, error = program(code).communicate(timeout=60)
    assert error == ""
    assert int(out) < 40


def test_fingerprint(tmp_path):
    (tmp_path / "a").write_bytes(b"a photo")
    expected = "ATwOhIuR4KocWP8VlaBwfkRjd1Fz"
    for source in (tmp_path / "a", str(tmp_path / "a"), b"a photo", io.BytesIO(b"a photo"), Reader(b"a photo", 2)):
        assert ic.fingerprint(source) == expected
    assert ic.fingerprint(b"") == ic.fingerprint(io.BytesIO())
    assert ic.fingerprint(BIG) == ic.fingerprint(Reader(BIG))
