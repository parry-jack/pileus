"""Signing in, and its effect on an existing session."""

import threading

import pytest

import pileus as ic


def test_with_a_code(fake):
    fake.switch(first_try_refused=True)
    with fake.new() as icloud:
        assert icloud.session is None
        assert icloud.apple_account is None
        challenge = icloud.sign_in(fake.account, fake.password)
        assert isinstance(challenge, ic.CodeChallenge)
        assert icloud.session is None
        assert challenge.request_code() is ic.CodeDelivery.SENT
        with pytest.raises(ic.WrongCodeError) as caught:
            challenge.submit_code("654321")
        assert caught.value.operation == "submit a code"
        assert icloud.session is None
        assert challenge.submit_code("123 456") is None
        assert icloud.apple_account == fake.account
        assert icloud.photos.personal_library().kind is ic.LibraryKind.PERSONAL
        assert icloud.web_access() is ic.WebAccess.ALLOWED
        icloud.refresh()


def test_with_a_text_message(fake):
    with fake.new() as icloud:
        challenge = icloud.sign_in(fake.account, fake.password)
        phone = challenge.phone_numbers[0]
        assert isinstance(phone, ic.PhoneNumber)
        challenge.request_sms(phone)
        assert fake.state["texts_sent"] == [phone.id]
        with pytest.raises(ic.WrongCodeError):
            challenge.submit_sms_code(phone, "000000")
        challenge.submit_sms_code(phone, fake.code)
        assert icloud.session is not None
        with pytest.raises(ValueError, match="phone_numbers"):
            challenge.request_sms(ic.PhoneNumber(id=999, masked="12"))


def test_apple_can_send_no_code(fake):
    fake.switch(codes_declined=True)
    with fake.new() as icloud:
        assert icloud.sign_in(fake.account, fake.password).request_code() is ic.CodeDelivery.DECLINED


def test_a_trusted_account_needs_no_second_factor(fake, icloud):
    before = icloud.session
    assert icloud.sign_in(fake.account, fake.password) is None
    assert icloud.session != before


def test_with_a_security_key(fake):
    import base64

    fake.switch(security_key=True)

    def sign(challenge):
        data = b"\1\2\3"
        asked = {
            "authenticator_data": base64.b64encode(data).decode(),
            "client_data_hash": base64.b64encode(challenge.client_data_hash).decode(),
        }
        signature = base64.b64decode(fake.ask("sign-with-key", asked)["signature"])
        return ic.SecurityKeyAssertion(
            credential_id=challenge.credential_ids[0], authenticator_data=data, signature=signature, user_handle=b"user"
        )

    with fake.new() as icloud:
        challenge = icloud.sign_in(fake.account, fake.password)
        assert isinstance(challenge, ic.SecurityKeyChallenge)
        assert challenge.relying_party_id == "apple.com"
        assert challenge.credential_ids == (b"\xab\xcd\xef",)
        assert challenge.client_data.startswith(b'{"type":"webauthn.get"')
        with pytest.raises(ic.SecurityKeyError):
            challenge.submit(
                ic.SecurityKeyAssertion(credential_id=b"\xab\xcd\xef", authenticator_data=b"\1", signature=b"wrong")
            )
        assert icloud.session is None
        challenge.submit(sign(challenge))
        assert icloud.apple_account == fake.account


def test_what_can_be_wrong(fake, icloud):
    before = icloud.session
    with pytest.raises(ic.WrongPasswordError):
        icloud.sign_in(fake.account, "wrong")
    fake.switch(other_region="icloud.com.cn")
    with pytest.raises(ic.OtherRegionError) as caught:
        icloud.sign_in(fake.account, fake.password)
    assert caught.value.domain == "icloud.com.cn"
    for account, password in (("", "x"), ("  ", "x"), (fake.account, "")):
        with pytest.raises(ValueError):
            icloud.sign_in(account, password)
    # The existing session still works.
    fake.switch(other_region=None)
    assert icloud.session == before
    icloud.photos.libraries()


def test_after_too_many_guesses_apple_is_left_alone(own_fake):
    own_fake.switch(account_locked=True)
    with own_fake.new() as icloud, pytest.raises(ic.AccountLockedError):
        icloud.sign_in(own_fake.account, own_fake.password)
    own_fake.switch(account_locked=False)
    asked = len(own_fake.state["requests"])
    # A new object doesn't reset the delay, which exceeds 30 seconds.
    other = own_fake.new()
    threading.Timer(0.5, other.close).start()
    with pytest.raises(ic.ClosedError):
        other.sign_in(own_fake.account, own_fake.password)
    assert len(own_fake.state["requests"]) == asked


def test_a_challenge_that_nobody_answers_changes_nothing(fake, icloud):
    before = icloud.session
    fake.switch(always_second_factor=True)
    assert isinstance(icloud.sign_in(fake.account, fake.password), ic.CodeChallenge)
    assert icloud.session == before
    icloud.photos.libraries()


def test_nobody_is_signed_in(fake):
    with fake.new() as icloud:
        for call in (icloud.refresh, icloud.web_access, icloud.photos.libraries, icloud.photos.personal_library):
            with pytest.raises(ic.SignedOutError, match="nobody is signed in"):
                call()


def test_a_session_that_ended_is_renewed(fake, icloud, personal):
    fake.ask("end-sessions")
    assert next(personal.changes()).changes == ()
    fake.ask("sign-out")
    with pytest.raises(ic.SignedOutError):
        next(personal.changes())
    # The object is reusable after a new sign-in, but its libraries are not.
    assert icloud.sign_in(fake.account, fake.password) is None
    with pytest.raises(RuntimeError, match="earlier sign-in"):
        next(personal.changes())
    assert next(icloud.photos.personal_library().changes()).changes == ()
    assert icloud.photos.personal_library() == personal


def test_web_access(fake, icloud):
    fake.switch(web_access=False)
    assert icloud.web_access() is ic.WebAccess.DISABLED
    fake.switch(web_access=True, advanced_data_protection=True)
    assert icloud.web_access() is ic.WebAccess.APPROVAL_REQUIRED


def test_wrong_options(fake):
    for timeout in (0, -1, float("nan")):
        with pytest.raises(ValueError):
            fake.new(timeout=timeout)
    fake.new(timeout=float("inf"))
    fake.new(timeout=1e300)
    with pytest.raises(ValueError, match="https"):
        ic.ICloud(
            endpoints=ic.Endpoints(auth="http://example.com", setup="https://example.com", home="https://example.com")
        )
    with pytest.raises(TypeError):
        fake.new().sign_in(None, "x")
