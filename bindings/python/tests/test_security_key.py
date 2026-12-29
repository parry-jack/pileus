"""Signing with a simulated USB security key below python-fido2."""

import base64
import hashlib
import struct

import pytest
from fido2 import cbor
from fido2.ctap import STATUS, CtapDevice, CtapError
from fido2.ctap1 import APDU
from fido2.hid import CAPABILITY, CTAPHID, CtapHidDevice

import pileus as ic
from pileus.security_key import sign


class Key(CtapDevice):
    """A USB security key that answers CTAP messages from python-fido2."""

    def __init__(self, fake, *, mine=True, answer=None, u2f=False):
        self.fake, self.mine, self.answer, self.u2f = fake, mine, answer, u2f
        self.closed, self.touches = False, 0

    @property
    def capabilities(self):
        return 0 if self.u2f else CAPABILITY.CBOR

    def close(self):
        self.closed = True

    @classmethod
    def list_devices(cls):
        raise NotImplementedError

    def signature(self, data, client_data_hash):
        asked = {"authenticator_data": data, "client_data_hash": client_data_hash}
        asked = {name: base64.b64encode(value).decode() for name, value in asked.items()}
        return base64.b64decode(self.fake.ask("sign-with-key", asked)["signature"])

    def call(self, cmd, data=b"", event=None, on_keepalive=None):
        if cmd == CTAPHID.MSG:
            return self.old_message(data)
        assert cmd == CTAPHID.CBOR
        command, body = data[0], cbor.decode(data[1:]) if data[1:] else {}
        if command == 4:  # authenticatorGetInfo
            return b"\0" + cbor.encode({1: ["FIDO_2_0"], 3: b"\0" * 16, 4: {"up": True}})
        assert command == 2  # authenticatorGetAssertion
        if not self.mine or not any(key["id"] == b"\xab\xcd\xef" for key in body[3]):
            return bytes([CtapError.ERR.NO_CREDENTIALS])
        if body.get(5, {}).get("up", True):
            if on_keepalive:
                on_keepalive(STATUS.UPNEEDED)
            if self.answer is not None:
                if self.answer == CtapError.ERR.KEEPALIVE_CANCEL:
                    assert event.wait(5)
                return bytes([self.answer])
            self.touches += 1
        about = hashlib.sha256(body[1].encode()).digest() + b"\1" + struct.pack(">I", 7)
        signed = {1: {"type": "public-key", "id": b"\xab\xcd\xef"}, 2: about, 3: self.signature(about, body[2])}
        return b"\0" + cbor.encode(signed | {4: {"id": b"user"}})

    def old_message(self, data):
        """Answers a U2F request: CLA, INS, P1, P2, three length bytes, and the data."""
        if data[1] == 3:
            return b"U2F_V2" + struct.pack(">H", APDU.OK)
        assert data[1] == 2
        body = data[7:]
        client_data_hash, application, id_ = body[:32], body[32:64], body[65 : 65 + body[64]]
        if id_ != b"\xab\xcd\xef":
            return struct.pack(">H", APDU.WRONG_DATA)
        self.touches += 1
        if data[2] == 7 or self.touches < 3:
            return struct.pack(">H", APDU.USE_NOT_SATISFIED)
        about = b"\1" + struct.pack(">I", 7)
        signature = self.signature(application + about, client_data_hash)
        return about + signature + struct.pack(">H", APDU.OK)


@pytest.fixture
def connect(monkeypatch):
    def connect(*keys):
        monkeypatch.setattr(CtapHidDevice, "list_devices", classmethod(lambda _: iter(keys)))
        return keys

    return connect


@pytest.fixture
def challenge(fake):
    fake.switch(security_key=True)
    with fake.new() as icloud:
        yield icloud.sign_in(fake.account, fake.password)


def test_sign_in(fake, connect):
    fake.switch(security_key=True)
    foreign, key = connect(Key(fake, mine=False), Key(fake))
    touches = []
    with fake.new() as icloud:
        challenge = icloud.sign_in(fake.account, fake.password)
        assertion = sign(challenge, on_touch=lambda: touches.append(1))
        assert (assertion.credential_id, assertion.user_handle) == (b"\xab\xcd\xef", b"user")
        challenge.submit(assertion)
        assert icloud.apple_account == fake.account
    assert (touches, key.touches) == ([1], 1)
    assert foreign.closed
    assert key.closed


def test_an_old_key(fake, connect, challenge):
    foreign = Key(fake, mine=False)
    connect(foreign, Key(fake, u2f=True))
    touches = []
    challenge.submit(sign(challenge, on_touch=lambda: touches.append(1)))
    assert touches == [1]


@pytest.mark.parametrize(
    ("options", "words"),
    [
        ({"mine": False}, "not registered"),
        ({"answer": CtapError.ERR.OPERATION_DENIED}, "refused"),
        ({"answer": CtapError.ERR.KEEPALIVE_CANCEL}, "in time"),
        ({"answer": CtapError.ERR.PIN_INVALID}, "PIN is wrong"),
        ({"answer": CtapError.ERR.PIN_BLOCKED}, "PIN is blocked"),
        ({"answer": CtapError.ERR.PIN_AUTH_BLOCKED}, "PIN is blocked"),
        (None, "no security key"),
    ],
)
def test_what_can_be_wrong(fake, connect, challenge, options, words):
    keys = connect() if options is None else connect(Key(fake, **options))
    with pytest.raises(ic.SecurityKeyError, match=words) as caught:
        sign(challenge, timeout=1)
    assert caught.value.operation == "sign with a security key"
    assert all(key.closed for key in keys)


def test_callbacks_that_raise(fake, connect, challenge):
    (key,) = connect(Key(fake))
    trouble = KeyError("mine")

    def touch():
        raise trouble

    with pytest.raises(KeyError) as caught:
        sign(challenge, on_touch=touch)
    assert caught.value is trouble
    assert key.closed
    with pytest.raises(ValueError):
        sign(challenge, timeout=0)


def test_a_key_that_somebody_unplugs(fake, connect, challenge):
    (key,) = connect(Key(fake))
    trouble = OSError(19, "No such device")

    def unplug(*_, **__):
        raise trouble

    key.call = unplug
    with pytest.raises(ic.SecurityKeyError, match="connection to the key") as caught:
        sign(challenge)
    assert caught.value.__cause__ is trouble

    def touch():
        raise trouble

    # Exceptions of a callback are passed on unchanged.
    connect(Key(fake))
    with pytest.raises(OSError, match="No such device") as mine:
        sign(challenge, on_touch=touch)
    assert mine.value is trouble


class KeyWithPin(Key):
    """Requires a PIN."""

    PIN = "1234"

    def call(self, cmd, data=b"", event=None, on_keepalive=None):
        from cryptography.hazmat.primitives.asymmetric import ec
        from fido2.ctap2.pin import PinProtocolV1

        command, body = data[0], cbor.decode(data[1:]) if data[1:] else {}
        if command == 4:
            info = {1: ["FIDO_2_0"], 3: b"\0" * 16, 4: {"up": True, "clientPin": True}, 6: [1]}
            return b"\0" + cbor.encode(info)
        if command == 6:  # authenticatorClientPIN
            if body[2] == 2:  # getKeyAgreement
                self.private = ec.generate_private_key(ec.SECP256R1())
                numbers = self.private.public_key().public_numbers()
                x, y = (n.to_bytes(32, "big") for n in (numbers.x, numbers.y))
                return b"\0" + cbor.encode({1: {1: 2, 3: -25, -1: 1, -2: x, -3: y}})
            assert body[2] == 5  # getPinToken
            peer = ec.EllipticCurvePublicNumbers(
                int.from_bytes(body[3][-2], "big"), int.from_bytes(body[3][-3], "big"), ec.SECP256R1()
            )
            shared = hashlib.sha256(self.private.exchange(ec.ECDH(), peer.public_key())).digest()
            if PinProtocolV1().decrypt(shared, body[6]) != hashlib.sha256(self.PIN.encode()).digest()[:16]:
                return bytes([CtapError.ERR.PIN_INVALID])
            self.token = b"t" * 16
            return b"\0" + cbor.encode({2: PinProtocolV1().encrypt(shared, self.token)})
        if body.get(5, {}).get("up", True):
            if 6 not in body:
                return bytes([CtapError.ERR.PUAT_REQUIRED])
            assert body[6] == PinProtocolV1().authenticate(self.token, body[2])
        return super().call(cmd, data, event, on_keepalive)


def test_a_key_that_wants_its_pin(fake, connect, challenge):
    connect(KeyWithPin(fake))
    with pytest.raises(ic.SecurityKeyError, match="requires its PIN"):
        sign(challenge)
    with pytest.raises(ic.SecurityKeyError, match="PIN is wrong") as caught:
        sign(challenge, ask_pin=lambda: "9876")
    assert "9876" not in repr(caught.value.__cause__)
    challenge.submit(sign(challenge, ask_pin=lambda: "1234"))
