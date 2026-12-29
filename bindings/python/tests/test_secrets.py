"""Secrets must not appear anywhere, and objects of an account can't be copied."""

import copy
import json
import pickle
import traceback

import pytest

import pileus as ic

from .conftest import lock


def test_what_is_shown(fake, icloud, personal, shared):
    fake.switch(always_second_factor=True)
    code = icloud.sign_in(fake.account, fake.password)
    fake.switch(security_key=True)
    key = icloud.sign_in(fake.account, fake.password)
    album_id = ic.new_album_id()
    shown = {
        "<ICloud>": icloud,
        "<Session>": icloud.session,
        "<CodeChallenge>": code,
        "<SecurityKeyChallenge>": key,
        "<Photos>": icloud.photos,
        "<Library kind='personal'>": personal,
        "<Library kind='shared'>": shared,
        f"<Album id='{album_id}'>": icloud.photos.create_album("My diary", album_id=album_id),
        "<SecurityKeyAssertion>": ic.SecurityKeyAssertion(
            credential_id=b"secret", authenticator_data=b"secret", signature=b"secret"
        ),
    }
    for text, thing in shown.items():
        assert repr(thing) == str(thing) == f"{thing}" == text
        for inner in (getattr(thing, "_inner", None), getattr(thing, "_run", None)):
            assert fake.account not in repr(inner)
        if text != "<SecurityKeyAssertion>":
            for copied in (pickle.dumps, copy.copy, copy.deepcopy):
                with pytest.raises(TypeError, match="pickled"):
                    copied(thing)


def test_errors_and_their_tracebacks(fake, own_fake, icloud, tmp_path):
    wrong_code = "".join(["654", "321"])  # Split, because a traceback shows this line.
    session = json.loads(icloud.session.to_json())
    secrets = [fake.account, fake.password, wrong_code, session["token"], session["trust"], session["client"]]
    secrets += [cookie["value"] for cookie in session["cookies"] if len(cookie["value"]) > 3]
    assert all(secrets)
    assert len(secrets) > 6
    (tmp_path / "s").touch(0o600)
    (tmp_path / "s").write_text(icloud.session.to_json()[:-1])
    (tmp_path / "later").touch(0o600)
    (tmp_path / "later").write_text(json.dumps(session | {"version": 2}))
    folder = tmp_path / "folder"
    folder.mkdir()
    own = ic.ICloud.open(folder / "s", endpoints=fake.endpoints)
    lock(folder / "s")
    with pytest.warns(ic.SessionNotSavedWarning):
        fake.sign_in(own)
    own_session = json.loads(own.session.to_json())
    secrets += [own_session["token"], own_session["trust"]]

    def try_code(code):
        fake.switch(always_second_factor=True)
        icloud.sign_in(fake.account, fake.password).submit_code(code)

    def try_sms_code(code):
        fake.switch(always_second_factor=True)
        challenge = icloud.sign_in(fake.account, fake.password)
        challenge.request_sms(challenge.phone_numbers[0])
        challenge.submit_sms_code(challenge.phone_numbers[0], code)

    def busy():
        # A separate server, because the rate limit applies to all requests.
        own_fake.fail("signin/init", 503, Retry_After="3600")
        own_fake.new().sign_in(fake.account, fake.password)

    calls = [
        lambda: try_code(wrong_code),
        lambda: try_sms_code(wrong_code),
        busy,
        own.close,  # Saving the session fails.
        lambda: ic.Session.load(tmp_path / "later"),
        lambda: try_code(wrong_code + "\udcff"),
        lambda: icloud.sign_in(fake.account, fake.password + "\udcff"),
        lambda: icloud.sign_in(fake.account + "\udcff", fake.password),
        lambda: icloud.sign_in(fake.account, fake.password.encode()),
        lambda: icloud.sign_in("wrong" + fake.account, fake.password),
        lambda: ic.Session.load(tmp_path / "s"),
        lambda: ic.Session.from_json(icloud.session.to_json() + "\udcff"),
        icloud.refresh,
        icloud.photos.libraries,
    ]
    for number, call in enumerate(calls):
        if number == len(calls) - 2:
            fake.ask("sign-out")
        with pytest.raises((ic.ICloudError, ValueError, TypeError, PermissionError)) as caught:
            call()
        error = caught.value
        assert not isinstance(error, UnicodeError)
        text = "".join(traceback.format_exception(error)) + repr(error) + repr(vars(error)) + repr(error.args)
        # Tools such as Sentry report local variables.
        frame = error.__traceback__
        while frame is not None:
            if frame.tb_frame.f_globals["__name__"].startswith("pileus"):
                text += repr(frame.tb_frame.f_locals)
            frame = frame.tb_next
        for secret in secrets:
            assert secret not in text, (number, type(error))
