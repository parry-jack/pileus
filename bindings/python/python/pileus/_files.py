"""Reading sources, writing downloads, and the session file."""

import contextlib
import errno
import io
import os
import secrets
import stat
import sys
import time
import warnings
from collections.abc import Buffer, Callable, Generator
from contextlib import contextmanager
from dataclasses import dataclass
from datetime import datetime, timedelta
from typing import cast

from . import _core
from ._errors import SessionExposedWarning
from ._types import EPOCH, Source, StrPath, SupportsWrite

_PIECE = 256 * 1024
_LARGEST_SIZE = 2**63 - 1
_MOST_LINKS = 40
# How long to wait while another program reads or replaces the session file, in seconds.
_LONGEST_USE = 1
_HERE = os.path.dirname(__file__)


def text_path(path: StrPath) -> str:
    """Return a path as `str`. Raises `TypeError` for bytes."""
    text = cast("object", os.fspath(path))
    if not isinstance(text, str):
        raise TypeError("a path must be a str, or a PathLike of one")
    return text


def file_path(path: StrPath) -> str:
    """Return the absolute path of a file. Raises `IsADirectoryError` for a path that ends in a slash."""
    text = text_path(path)
    if text.endswith((os.sep, os.altsep or os.sep)):
        raise IsADirectoryError(errno.EISDIR, os.strerror(errno.EISDIR), text)
    return os.path.abspath(text)


class Reader:
    """Reads a source in pieces, on the calling thread. `size` is None if it is unknown.

    `rewind` returns to the start position. It is None for a source that can only be read once, such as a pipe.
    """

    __slots__ = ("_done", "_read", "_rewind", "size")

    def __init__(
        self, read: Callable[[int], object], size: int | None, rewind: Callable[[], object] | None = None
    ) -> None:
        self._read = read
        self._rewind = rewind
        self._done = 0
        self.size = size

    def __call__(self) -> bytes:
        """Return the next piece, or empty bytes at the end. Raises `ValueError` if the length differs from `size`."""
        piece = self._read(_PIECE)
        if isinstance(piece, str):
            raise TypeError("the source returned text: open the file in binary mode")
        if piece is None:
            raise BlockingIOError(errno.EAGAIN, "the source is non-blocking and has no data yet")
        if not isinstance(piece, bytes):
            piece = bytes(memoryview(cast("Buffer", piece)))
        self._done += len(piece)
        if self.size is not None:
            if self._done > self.size:
                raise ValueError(f"the source is longer than its size of {self.size} bytes")
            if not piece and self._done < self.size:
                raise ValueError(f"the source ended after {self._done} of {self.size} bytes")
        return piece

    @property
    def can_start_over(self) -> bool:
        """Whether the source can be read more than once."""
        return self._rewind is not None

    def start_over(self) -> None:
        """Return to the start position."""
        if self._rewind is None:
            raise io.UnsupportedOperation("this source can only be read once")
        self._rewind()
        self._done = 0

    def fingerprint(self) -> str:
        """Read everything and return its fingerprint."""
        fingerprinter = _core.Fingerprinter()
        while piece := self():
            fingerprinter.update(piece)
        return fingerprinter.finish()


@dataclass(frozen=True, slots=True)
class OpenSource:
    """A source that is ready to be read."""

    reader: Reader
    filename: str | None
    """The name of the file. Only set for a path."""
    modified_at: datetime | None
    """The modification time of the file, in the local time zone. Only set for a path."""


@contextmanager
def open_source(source: Source, size: int | None = None) -> Generator[OpenSource]:
    """Open a source, and close it afterwards if it was opened here.

    After an error a file object is rewound to its start position. Otherwise a repeated call would silently send only
    the rest of the file.
    """
    if size is not None and not 0 <= size <= _LARGEST_SIZE:
        raise ValueError("size must not be negative")
    if isinstance(source, str | os.PathLike):
        path = text_path(source)
        with open(path, "rb", buffering=0) as file:
            status = os.fstat(file.fileno())
            # Only regular files know their size. A named pipe does not.
            announced = status.st_size if size is None and stat.S_ISREG(status.st_mode) else size
            rewind = (lambda: file.seek(0)) if _seekable(file) else None
            modified_at = _local_time(status.st_mtime_ns)
            yield OpenSource(Reader(file.read, announced, rewind), os.path.basename(path), modified_at)
    elif isinstance(source, Buffer):
        with memoryview(source) as view, view.cast("B") as data:
            announced = len(data) if size is None else size
            memory = _Memory(data)
            yield OpenSource(Reader(memory.read, announced, memory.rewind), None, None)
    elif callable(getattr(source, "read", None)):
        seekable = _seekable(source)
        if seekable is None:
            yield OpenSource(Reader(source.read, size), None, None)
            return
        start = seekable.tell()
        reader = Reader(source.read, _rest_of(seekable) if size is None else size, lambda: seekable.seek(start))
        try:
            yield OpenSource(reader, None, None)
        except BaseException:
            # If rewinding fails too, the first error is the useful one.
            with contextlib.suppress(Exception):
                reader.start_over()
            raise
    else:
        raise TypeError(f"a source is a path, bytes or a file object, not {type(source).__name__}")


def _local_time(nanoseconds: int) -> datetime | None:
    try:
        # Not fromtimestamp, which rounds.
        return (EPOCH + timedelta(microseconds=nanoseconds // 1000)).astimezone()
    except (OverflowError, OSError, ValueError):
        # Some file systems return invalid times.
        return None


class _Memory:
    """Reads from bytes in memory."""

    __slots__ = ("_data", "_position")

    def __init__(self, data: memoryview) -> None:
        self._data = data
        self._position = 0

    def read(self, size: int) -> bytes:
        piece = bytes(self._data[self._position : self._position + size])
        self._position += len(piece)
        return piece

    def rewind(self) -> None:
        self._position = 0


def _seekable(source: object) -> io.IOBase | None:
    """Return the source as a seekable file, or None if it is not seekable."""
    seekable = getattr(source, "seekable", None)
    if not callable(seekable) or not seekable():
        return None
    file = cast("io.IOBase", source)
    if sys.platform == "win32":
        # On Windows, pipes claim to be seekable and empty.
        with contextlib.suppress(AttributeError, OSError, ValueError):
            if not stat.S_ISREG(os.fstat(file.fileno()).st_mode):
                return None
    return file


def _rest_of(file: io.IOBase) -> int:
    """Return the number of bytes from the current position to the end."""
    here = file.tell()
    end = file.seek(0, io.SEEK_END)
    file.seek(here)
    return max(end - here, 0)


def fingerprint(source: Source) -> str:
    """Return the fingerprint of a file, as Apple calculates it.

    If it equals `FileInfo.fingerprint`, the file is identical to the one in iCloud. A file object is read from its
    current position to its end.
    """
    with open_source(source) as opened:
        # The length does not matter here.
        opened.reader.size = None
        return opened.reader.fingerprint()


def target_path(path: StrPath, *, overwrite: bool) -> str:
    """Check that a download can be written to this path, before it starts."""
    target = file_path(path)
    try:
        mode = os.lstat(target).st_mode
    except FileNotFoundError:
        return target
    if stat.S_ISDIR(mode):
        raise IsADirectoryError(errno.EISDIR, os.strerror(errno.EISDIR), target)
    if not overwrite:
        raise FileExistsError(errno.EEXIST, os.strerror(errno.EEXIST), target)
    return target


def writer(target: SupportsWrite) -> Callable[[bytes], object]:
    """Return a function that writes all of a piece, even if `write` of the target takes only a part."""
    if isinstance(target, io.TextIOBase) or not callable(getattr(target, "write", None)):
        raise TypeError(f"a target is a path or a file object in binary mode, not {type(target).__name__}")
    # Raw files return None if nothing was written.
    is_raw = isinstance(target, io.RawIOBase)

    def write(data: bytes) -> None:
        while data:
            written = target.write(data)
            if written is None and is_raw:
                raise BlockingIOError(errno.EAGAIN, "the target is non-blocking and not ready")
            if not isinstance(written, int) or isinstance(written, bool) or written >= len(data):
                return
            if written <= 0:
                raise OSError(errno.EIO, "the target accepts no more data")
            data = data[written:]

    return write


def check_private(descriptor: int, path: str) -> None:
    """Raise `PermissionError` if the file belongs to another user, and warn if others can read or change it."""
    if sys.platform == "win32":
        return
    status = os.fstat(descriptor)
    _check_owner(status, path)
    if status.st_mode & (stat.S_IRWXG | stat.S_IRWXO):
        words = f"others can read or change {path} and use it to sign in to your account: run chmod 600 on it"
        warnings.warn(words, SessionExposedWarning, skip_file_prefixes=(_HERE,))


def _check_owner(status: os.stat_result, path: str) -> None:
    # Files of root are accepted, and root accepts all files. This is common in containers.
    if sys.platform != "win32" and os.geteuid() not in (0, status.st_uid) and status.st_uid != 0:
        raise PermissionError(errno.EPERM, "this file belongs to another user", path)


def _behind_links(path: str) -> str:
    """Resolve symbolic links. Raises `PermissionError` for a link of another user, which could point to any file."""
    for _ in range(_MOST_LINKS):
        try:
            status = os.lstat(path)
        except FileNotFoundError:
            return path
        if not stat.S_ISLNK(status.st_mode):
            return path
        _check_owner(status, path)
        path = os.path.join(os.path.dirname(path), os.readlink(path))
    raise OSError(errno.ELOOP, os.strerror(errno.ELOOP), path)


def when_free[T](call: Callable[[], T]) -> T:
    """Open or replace a file, and retry for a moment if Windows refuses because another program is using it."""
    end = time.monotonic() + _LONGEST_USE
    while True:
        try:
            return call()
        except PermissionError:
            if sys.platform != "win32" or time.monotonic() > end:
                raise
        time.sleep(0.01)


def write_private(path: str, text: Callable[[], str]) -> None:
    """Write a file atomically, readable only by its owner.

    `text` is a function so that its result is never in a local variable, which error reporters such as Sentry send
    along.
    """
    # Replace the target of a link, not the link.
    path = _behind_links(path)
    temporary = os.path.join(os.path.dirname(path), f".icloud-{secrets.token_hex(8)}")
    try:
        # Inside the block, so that the file is removed even if this is interrupted.
        descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with open(descriptor, "w", encoding="utf-8") as file:
            file.write(text())
            file.flush()
            os.fsync(descriptor)
        when_free(lambda: os.replace(temporary, path))
    finally:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(temporary)
