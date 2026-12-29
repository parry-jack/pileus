"""The account: signing in, the session and its file."""

import errno
import os
import threading
import warnings
from collections.abc import Callable
from types import TracebackType
from typing import Self

from . import _core
from ._errors import SessionNotSavedWarning
from ._files import check_private, file_path, text_path, when_free, write_private
from ._photos import Photos
from ._types import (
    CodeDelivery,
    Endpoints,
    Handle,
    PhoneNumber,
    SecurityKeyAssertion,
    StrPath,
    Unpicklable,
    WebAccess,
)

_HERE = os.path.dirname(__file__)


class Session(Unpicklable):  # noqa: PLW1641, hashing it is not useful
    """The credentials of a signed-in account. Keep them like a password.

    Apple renews a session from time to time, so store it again after it has changed.
    """

    __slots__ = ("_inner",)
    _inner: _core.Session

    def __init__(self) -> None:
        """Raise `TypeError`. Use `from_json`, `load` or `ICloud.session`."""
        raise TypeError("a Session comes from Session.from_json, Session.load or ICloud.session")

    @classmethod
    def _of(cls, core: _core.Session) -> Self:
        session = cls.__new__(cls)
        session._inner = core
        return session

    @classmethod
    def from_json(cls, text: str) -> Self:
        """Read the output of `to_json`. Raises `ValueError` if it is not a session."""
        try:
            secret = _core.Secret("the session", text)
        finally:
            # Error reporters such as Sentry send local variables along.
            del text
        return cls._of(_core.Session.from_json(secret))

    def to_json(self) -> str:
        """Return the whole session as JSON, credentials included."""
        return self._inner.to_json()

    @classmethod
    def load(cls, path: StrPath) -> Self:
        """Read a file written by `save` or `ICloud.open`. Raises `ValueError` if it is not a session.

        Raises `PermissionError` if the file belongs to another user: with a session of theirs, your photos would go to
        their account. Warns with `SessionExposedWarning` if others can read or change it.
        """
        name = text_path(path)
        with when_free(lambda: open(name, "rb")) as file:
            check_private(file.fileno(), file.name)
            # Not stored in a local variable, since error reporters such as Sentry send those along.
            return cls._of(_core.Session.from_bytes(file.read()))

    def save(self, path: StrPath) -> None:
        """Write the session to a file that only its owner can read, replacing it atomically.

        Symbolic links are followed. Raises `PermissionError` if the link belongs to another user.
        """
        write_private(text_path(path), self._inner.to_json)

    @property
    def apple_account(self) -> str:
        """The Apple Account the session belongs to."""
        return self._inner.apple_account

    def __eq__(self, other: object) -> bool:
        return self._inner == other._inner if isinstance(other, Session) else NotImplemented

    def __repr__(self) -> str:
        return "<Session>"


class ICloud(Unpicklable):
    """An Apple Account.

    `open` keeps the session in a file. To store it yourself, pass a `session` and `on_session_change`, which is called
    at the end of each call that changed the session, on the same thread. It is never called twice at the same time. If
    it raises, the call still returns its result, with a `SessionNotSavedWarning`. Later calls try again, and `close`
    raises the exception if that fails too.

    Creating an `ICloud` sends no request. It is thread-safe, but cannot be used after a fork.

    `timeout` is how many seconds to wait for a response, or for any progress in a transfer. The total length of a
    transfer is not limited.
    """

    def __init__(
        self,
        session: Session | None = None,
        *,
        timeout: float = 60.0,
        on_session_change: Callable[[Session], object] | None = None,
        endpoints: Endpoints | None = None,
    ) -> None:
        servers = None if endpoints is None else (endpoints.auth, endpoints.setup, endpoints.home)
        self._inner = _core.ICloud(None if session is None else session._inner, timeout, servers)
        self._process = os.getpid()
        self._keep_session = on_session_change
        # The session that was last stored, and whether a thread is storing one now. The lock protects these two.
        self._kept = session
        self._is_keeping = False
        self._lock = threading.Lock()

    @classmethod
    def open(cls, path: StrPath, *, timeout: float = 60.0, endpoints: Endpoints | None = None) -> Self:
        """Read the session from a file, if it exists, and keep the file up to date.

        The file is replaced atomically at the end of each call that changed the session, and only its owner can read
        it. If it cannot be written, the call still returns its result, with a `SessionNotSavedWarning`. Later calls try
        again, and `close` raises the error if that fails too. Don't share a session file between programs.
        """
        path = file_path(path)
        folder = os.path.dirname(path)
        if not os.path.isdir(folder):
            # Fail before the user has typed in a code.
            raise FileNotFoundError(errno.ENOENT, os.strerror(errno.ENOENT), folder)
        try:
            session = Session.load(path)
        except FileNotFoundError:
            session = None
        return cls(session, timeout=timeout, endpoints=endpoints, on_session_change=lambda session: session.save(path))

    @property
    def session(self) -> Session | None:
        """The current session, or None before the first sign-in. It stays readable after `close`."""
        core = self._inner.session()
        return None if core is None else Session._of(core)

    @property
    def apple_account(self) -> str | None:
        """The Apple Account that is signed in, or None before the first sign-in."""
        session = self.session
        return None if session is None else session.apple_account

    @property
    def photos(self) -> Photos:
        """The photos of this account. Sends no request."""
        return Photos._of(self._inner, self._run)

    def sign_in(self, apple_account: str, password: str) -> "CodeChallenge | SecurityKeyChallenge | None":
        """Sign in. Returns None when signed in, or a challenge if Apple asks for a second factor.

        A failed or unfinished sign-in keeps the earlier session. After signing in again, get libraries and albums from
        `photos` again: earlier objects no longer work.

        Raises `WrongPasswordError`, `TooManyTriesError`, `AccountLockedError` or `OtherRegionError`. Don't retry
        automatically: Apple locks an account after several wrong passwords.
        """
        try:
            name = _core.Secret("the Apple Account", apple_account)
            secret = _core.Secret("the password", password)
        finally:
            # Error reporters such as Sentry send local variables along.
            del apple_account, password
        challenge = self._run(self._inner.sign_in, name, secret)
        if isinstance(challenge, _core.CodeChallenge):
            return CodeChallenge._of(challenge, self._run)
        if isinstance(challenge, _core.SecurityKeyChallenge):
            return SecurityKeyChallenge._of(challenge, self._run)
        return None

    def refresh(self) -> None:
        """Check the session with Apple, and renew it if it has expired. Other calls do this automatically.

        `SignedOutError` means that a person has to sign in again. A `TemporaryError` says nothing about the session.
        """
        self._run(self._inner.refresh)

    def web_access(self) -> WebAccess:
        """Ask whether iCloud on the web is turned on for this account. Pileus depends on it."""
        return WebAccess(self._run(self._inner.web_access))

    def close(self) -> None:
        """Stop calls that are running in other threads. They and all later calls raise `ClosedError`.

        If the session could not be stored before, this tries once more, and raises the error if it fails.
        """
        self._close(may_raise=True)

    def _close(self, *, may_raise: bool) -> None:
        self._inner.close()
        # A forked child must not write the file, or wait for a lock that a thread of the parent held.
        if self._process == os.getpid():
            self._keep(may_raise=may_raise)

    def __enter__(self) -> Self:
        self._inner.check()
        return self

    def __exit__(
        self, kind: type[BaseException] | None, error: BaseException | None, traceback: TracebackType | None
    ) -> None:
        # An exception that ends the block takes precedence over one about the file.
        self._close(may_raise=error is None)

    def __repr__(self) -> str:
        return "<ICloud>"

    def _run[**P, T](self, call: Callable[P, T], /, *args: P.args, **kwargs: P.kwargs) -> T:
        """Make a call, and store the session if the call changed it."""
        self._inner.check()
        try:
            return call(*args, **kwargs)
        finally:
            self._keep(may_raise=False)

    def _keep(self, *, may_raise: bool) -> None:
        if self._keep_session is None:
            return
        while (session := self._begin_to_keep()) is not None:
            is_kept = False
            try:
                # Without the lock: the callback may wait for a thread that makes a call or closes this object.
                self._keep_session(session)
                is_kept = True
            except Exception as error:
                if may_raise:
                    raise
                # A warning, since an exception would hide the result of the call, such as the id of a new photo. The
                # text of other exceptions than OSError could contain the session.
                reason = str(error) if isinstance(error, OSError) else type(error).__name__
                words = f"the session could not be saved, and the next call tries again: {reason}"
                warnings.warn(words, SessionNotSavedWarning, skip_file_prefixes=(_HERE,))
                return
            finally:
                with self._lock:
                    self._is_keeping = False
                    if is_kept:
                        self._kept = session

    def _begin_to_keep(self) -> Session | None:
        """Return the session if it must be stored now. A thread that is already storing one checks again afterwards."""
        with self._lock:
            session = self.session
            if self._is_keeping or session is None or session == self._kept:
                return None
            self._is_keeping = True
            return session


class CodeChallenge(Handle[_core.CodeChallenge]):
    """A sign-in that needs a code. After a wrong code you can submit another one.

    If `submit_code` raises a `TemporaryError`, submit the same code again: the sign-in continues where it stopped.
    """

    __slots__ = ()

    @property
    def phone_numbers(self) -> tuple[PhoneNumber, ...]:
        """The phone numbers that can receive a code by text message."""
        return tuple(PhoneNumber(id=number, masked=masked) for number, masked in self._inner.phone_numbers())

    def request_code(self) -> CodeDelivery:
        """Ask Apple to show a code on the person's devices.

        `CodeDelivery.DECLINED` means that Apple sends none now. Some accounts get one as soon as the
        password is accepted.
        """
        return CodeDelivery(self._run(self._inner.request_code))

    def submit_code(self, code: str) -> None:
        """Finish the sign-in with the code from a device. Raises `WrongCodeError` if it is wrong."""
        try:
            secret = _core.Secret("the code", code)
        finally:
            del code
        self._run(self._inner.submit_code, secret)

    def request_sms(self, phone: PhoneNumber) -> None:
        """Send a code by text message to one of `phone_numbers`."""
        self._run(self._inner.request_sms, phone.id)

    def submit_sms_code(self, phone: PhoneNumber, code: str) -> None:
        """Finish the sign-in with the code sent to this phone. Raises `WrongCodeError` if it is wrong."""
        try:
            secret = _core.Secret("the code", code)
        finally:
            del code
        self._run(self._inner.submit_sms_code, phone.id, secret)

    def __repr__(self) -> str:
        return "<CodeChallenge>"


class SecurityKeyChallenge(Handle[_core.SecurityKeyChallenge]):
    """A sign-in that needs a security key. `pileus.security_key.sign` uses a key on USB.

    For any other key, pass `relying_party_id`, `credential_ids` and `client_data_hash` to `authenticatorGetAssertion`
    of CTAP2.
    """

    __slots__ = ()

    @property
    def relying_party_id(self) -> str:
        """The relying party, `apple.com`."""
        return self._inner.relying_party_id()

    @property
    def credential_ids(self) -> tuple[bytes, ...]:
        """The keys that are registered for this account."""
        return tuple(self._inner.credential_ids())

    @property
    def client_data(self) -> bytes:
        """The WebAuthn client data, as JSON."""
        return self._inner.client_data()

    @property
    def client_data_hash(self) -> bytes:
        """The SHA-256 of `client_data`, which the key signs."""
        return self._inner.client_data_hash()

    def submit(self, assertion: SecurityKeyAssertion) -> None:
        """Finish the sign-in with the signature. Raises `SecurityKeyError` if Apple rejects it."""
        self._run(self._submit, assertion)

    def _submit(self, assertion: SecurityKeyAssertion) -> None:
        self._inner.submit(
            assertion.credential_id, assertion.authenticator_data, assertion.signature, assertion.user_handle
        )

    def __repr__(self) -> str:
        return "<SecurityKeyChallenge>"
