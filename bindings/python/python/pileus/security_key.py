"""Sign in with a security key on USB. Requires `pip install "pileus[security-key]"`."""

from collections.abc import Callable, Sequence
from typing import Final, cast

from ._account import SecurityKeyChallenge
from ._errors import SecurityKeyError
from ._types import SecurityKeyAssertion

try:
    from fido2.client import ClientDataCollector, ClientError, Fido2Client, PinRequiredError, UserInteraction
    from fido2.ctap import CtapDevice, CtapError
    from fido2.ctap1 import APDU, ApduError, Ctap1
    from fido2.ctap2.base import Ctap2
    from fido2.ctap2.pin import ClientPin
    from fido2.hid import ConnectionFailure, CtapHidDevice
    from fido2.utils import sha256
    from fido2.webauthn import (
        CollectedClientData,
        PublicKeyCredentialCreationOptions,
        PublicKeyCredentialDescriptor,
        PublicKeyCredentialRequestOptions,
        PublicKeyCredentialType,
        UserVerificationRequirement,
    )
except ImportError as error:
    raise ImportError('security keys need python-fido2: pip install "pileus[security-key]"') from error

__all__ = ["sign"]

_OPERATION: Final = "sign with a security key"
_WRONG_PIN: Final = (CtapError.ERR.PIN_INVALID, CtapError.ERR.PIN_AUTH_INVALID)
_PIN_BLOCKED: Final = (CtapError.ERR.PIN_BLOCKED, CtapError.ERR.PIN_AUTH_BLOCKED)


def sign(
    challenge: SecurityKeyChallenge,
    *,
    ask_pin: Callable[[], str] | None = None,
    on_touch: Callable[[], object] | None = None,
    timeout: float = 60.0,
) -> SecurityKeyAssertion:
    """Sign the challenge with a security key on USB. Pass the result to `SecurityKeyChallenge.submit`.

    `on_touch` is called when the key waits for a touch, for up to `timeout` seconds. `ask_pin` is called if the key
    requires its PIN; most do not. A wrong PIN raises `SecurityKeyError` and is not asked for again, since a key locks
    itself after eight wrong ones. Both run on the calling thread, and their exceptions are passed on.

    `SecurityKeyError` also means that there is no key, that it is not registered for this Apple Account, or that nobody
    touched it. On Linux the user needs access to the device, which systemd grants to the user at the machine. On
    Windows this requires administrator rights.
    """
    if not timeout > 0:
        raise ValueError("timeout must be more than 0 seconds")
    devices: list[CtapHidDevice] = []
    person = _Person(ask_pin, on_touch)
    try:
        devices.extend(CtapHidDevice.list_devices())
        if not devices:
            raise _error("there is no security key on USB, or this user has no access to it")
        ids = challenge.credential_ids
        # If no key recognizes the account, try the first one: some keys only tell after their PIN.
        device = next((device for device in devices if _knows(device, challenge.relying_party_id, ids)), devices[0])
        return _sign_with(device, challenge, person, timeout)
    except ClientError as error:
        raise _explained(error) from error
    except (CtapError, ConnectionFailure, OSError) as error:
        # An unplugged key raises OSError, but so can a callback.
        if error is person.raised:
            raise
        raise _error("the connection to the key failed") from error
    finally:
        for device in devices:
            device.close()


class _Person(UserInteraction):
    def __init__(self, ask_pin: Callable[[], str] | None, on_touch: Callable[[], object] | None) -> None:
        self._ask_pin = ask_pin
        self._on_touch = on_touch
        self.raised: BaseException | None = None
        """The exception of a callback, which is passed on unchanged."""

    def prompt_up(self) -> None:
        self._call(self._on_touch)

    def request_pin(self, permissions: ClientPin.PERMISSION, rp_id: str | None) -> str | None:  # noqa: ARG002
        return self._call(self._ask_pin)

    def _call[T](self, ask: Callable[[], T] | None) -> T | None:
        try:
            return None if ask is None else ask()
        except BaseException as error:
            self.raised = error
            raise


class _AsAppleAsks(ClientDataCollector):
    """Returns the client data of the challenge unchanged, since Apple compares the exact bytes."""

    def __init__(self, challenge: SecurityKeyChallenge) -> None:
        self._challenge = challenge

    def collect_client_data(
        self,
        options: PublicKeyCredentialCreationOptions | PublicKeyCredentialRequestOptions,  # noqa: ARG002
    ) -> tuple[CollectedClientData, str]:
        return CollectedClientData(self._challenge.client_data), self._challenge.relying_party_id


def _sign_with(
    device: CtapDevice, challenge: SecurityKeyChallenge, person: _Person, timeout: float
) -> SecurityKeyAssertion:
    data = CollectedClientData(challenge.client_data)
    options = PublicKeyCredentialRequestOptions(
        challenge=data.challenge,
        timeout=max(1, round(timeout * 1000)),
        rp_id=challenge.relying_party_id,
        allow_credentials=[
            PublicKeyCredentialDescriptor(type=PublicKeyCredentialType.PUBLIC_KEY, id=id_)
            for id_ in challenge.credential_ids
        ],
        user_verification=UserVerificationRequirement.DISCOURAGED,
    )
    client = Fido2Client(device, _AsAppleAsks(challenge), person, extensions=[])
    answer = client.get_assertion(options).get_response(0)
    return SecurityKeyAssertion(
        credential_id=bytes(answer.raw_id),
        authenticator_data=bytes(answer.response.authenticator_data),
        signature=bytes(answer.response.signature),
        user_handle=bytes(answer.response.user_handle or b""),
    )


def _knows(device: CtapDevice, relying_party_id: str, credential_ids: Sequence[bytes]) -> bool:
    """Check without a touch whether a key is registered for the account."""
    nothing = b"\0" * 32
    try:
        key = Ctap2(device)
    except (ValueError, CtapError):
        return _knows_u2f(Ctap1(device), sha256(relying_party_id.encode()), credential_ids)
    for id_ in credential_ids:
        try:
            key.get_assertion(relying_party_id, nothing, [{"type": "public-key", "id": id_}], options={"up": False})
        except CtapError:
            continue
        return True
    return False


def _knows_u2f(key: Ctap1, application: bytes, credential_ids: Sequence[bytes]) -> bool:
    """Check a key that only supports U2F. The right one answers that it needs a touch."""
    for id_ in credential_ids:
        try:
            key.authenticate(b"\0" * 32, application, id_, check_only=True)
        except ApduError as error:
            if error.code == APDU.USE_NOT_SATISFIED:
                return True
    return False


def _error(why: str) -> SecurityKeyError:
    return SecurityKeyError(f"cannot {_OPERATION}: {why}", operation=_OPERATION)


def _explained(error: ClientError) -> SecurityKeyError:
    cause = cast("object", getattr(error, "cause", None))
    code = cause.code if isinstance(cause, CtapError) else None
    if isinstance(error, PinRequiredError):
        return _error("the key requires its PIN")
    if code in _WRONG_PIN:
        return _error("the PIN is wrong")
    if code in _PIN_BLOCKED:
        return _error("the PIN is blocked: unplug the key and try again, or reset it")
    if error.code == ClientError.ERR.DEVICE_INELIGIBLE:
        return _error("this key is not registered for the Apple Account")
    if error.code == ClientError.ERR.TIMEOUT:
        return _error("nobody touched the key in time")
    return _error("the key refused")
