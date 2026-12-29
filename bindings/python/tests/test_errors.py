"""The exception for each kind of error, and unexpected responses."""

import inspect
import pickle
import re
import time

import pytest

import pileus as ic
from pileus import _errors

from .conftest import WORKSPACE

ERRORS = [error for name, error in vars(ic).items() if name.endswith("Error") and issubclass(error, ic.ICloudError)]


def test_every_kind_has_an_exception():
    source = WORKSPACE / "crates/pileus/src/error.rs"
    enum = re.search(r"pub enum ErrorKind \{(.*?)\n\}", source.read_text(), re.DOTALL)
    assert enum is not None
    kinds = re.findall(r"^    (\w+),$", enum[1], re.MULTILINE)
    assert len(kinds) == 25
    assert set(kinds) - {"Io"} == set(_errors._CLASSES) - {"ProcessingTimeout"}
    # Every exception class is used.
    assert set(ERRORS) - set(_errors._CLASSES.values()) == {
        ic.ICloudError, ic.SignInError, ic.TemporaryError, ic.PartialError,
    }  # fmt: skip


def test_the_families():
    under = {base: {error for error in ERRORS if issubclass(error, base)} - {base} for base in ERRORS}
    assert under[ic.ICloudError] == set(ERRORS) - {ic.ICloudError}
    assert under[ic.SignInError] == {
        ic.WrongPasswordError, ic.WrongCodeError, ic.SecurityKeyError, ic.TooManyTriesError, ic.AccountLockedError,
        ic.OtherRegionError,
    }  # fmt: skip
    assert under[ic.TemporaryError] == {
        ic.BusyError, ic.UnreachableError, ic.TransferError, ic.ProcessingTimeoutError,
    }  # fmt: skip
    # Matches `Error::is_transient`.
    temporary = {kind for kind, error in _errors._CLASSES.items() if issubclass(error, ic.TemporaryError)}
    assert temporary == {"Busy", "Conflict", "Network", "Timeout", "ProcessingTimeout", "Incomplete"}


@pytest.mark.parametrize("error", ERRORS)
def test_errors_can_be_made_and_pickled(error):
    made = error("words", operation="move photos", status=503)
    again = pickle.loads(pickle.dumps(made))
    assert (type(again), str(again)) == (error, "words")
    assert (again.operation, again.status) == ("move photos", 503)
    assert vars(error()) == vars(pickle.loads(pickle.dumps(error())))


def test_when_the_next_try_can_be_made():
    error = _errors.make("TooManyTries", "words", "sign in", None, 80.0, None, None)
    assert isinstance(error, ic.TooManyTriesError)
    assert (error.retry_after, error.operation) == (80, "sign in")
    # Not temporary: programs must not retry with more guesses.
    assert not isinstance(error, ic.TemporaryError)


def test_busy(fake, personal):
    fake.fail("putAsset", 503)
    with pytest.raises(ic.BusyError) as caught:
        personal.upload(b"a", filename="a.JPG")
    error = caught.value
    assert (error.status, error.retry_after, error.operation) == (503, None, "upload a file")
    assert str(error) == "cannot upload a file: Apple is busy (status 503)"


def test_a_pause_is_one_for_all_calls(own_fake):
    fake = own_fake
    icloud = fake.sign_in(fake.new())
    personal = icloud.photos.personal_library()
    fake.fail("putAsset", 429, Retry_After="3600")
    with pytest.raises(ic.BusyError) as caught:
        personal.upload(b"a", filename="a.JPG")
    assert (caught.value.status, caught.value.retry_after) == (429, 3600)
    asked = len(fake.state["requests"])
    for call in (icloud.photos.libraries, icloud.refresh, lambda: personal.upload(b"a", filename="a.JPG")):
        with pytest.raises(ic.BusyError, match="retry in") as caught:
            call()
        assert caught.value.status is None
        assert 3500 < caught.value.retry_after < 3600
    assert len(fake.state["requests"]) == asked


def test_a_pause_is_one_for_all_sign_ins(own_fake):
    own_fake.fail("signin/init", 503, Retry_After="3600")
    for _ in range(3):
        with own_fake.new() as icloud, pytest.raises(ic.BusyError) as caught:
            icloud.sign_in(own_fake.account, own_fake.password)
        assert caught.value.retry_after > 3590
    assert own_fake.count("signin/init") == 1


def test_a_short_pause_is_waited_for(fake, personal):
    fake.fail("putAsset", 503, Retry_After="1")
    with pytest.raises(ic.BusyError) as caught:
        personal.upload(b"a", filename="a.JPG")
    assert caught.value.retry_after == 1
    start = time.monotonic()
    assert personal.photo(ic.PhotoId("a", "b")) is None
    assert 0.9 < time.monotonic() - start < 5


def test_signed_out_is_not_asked_again(fake, icloud, personal):
    fake.ask("sign-out")
    with pytest.raises(ic.SignedOutError):
        personal.photo(ic.PhotoId("a", "b"))
    asked = len(fake.state["requests"])
    with pytest.raises(ic.SignedOutError):
        icloud.photos.libraries()
    assert len(fake.state["requests"]) == asked
    with pytest.raises(ic.SignedOutError):
        icloud.refresh()
    assert len(fake.state["requests"]) > asked


def test_the_connection_breaks(fake, personal):
    fake.lose("putAsset")
    with pytest.raises(ic.UnreachableError) as caught:
        personal.upload(b"a", filename="a.JPG")
    # The cause must not contain the URL.
    assert isinstance(caught.value.__cause__, OSError)
    assert fake.endpoints.home.split(":")[-1] not in str(caught.value.__cause__)
    assert personal.upload(b"a", filename="a.JPG").created is False


def test_no_answer_in_time(fake, icloud):
    with fake.new(session=icloud.session, timeout=0.3) as impatient:
        personal = impatient.photos.personal_library()
        fake.stall("putAsset")
        with pytest.raises(ic.UnreachableError):
            personal.upload(b"a", filename="a.JPG")


@pytest.mark.parametrize("fault", ["wrong_size", "wrong_fingerprint"])
def test_other_bytes_arrive(fake, personal, fault):
    fake.switch(upload_fault=fault)
    with pytest.raises(ic.TransferError):
        personal.upload(b"abc", filename="a.JPG")


def test_reasons_against_a_file(fake, personal):
    fake.fail("putAsset", 415)
    with pytest.raises(ic.UnsupportedFileError):
        personal.upload(b"a", filename="a.JPG")
    fake.switch(storage_full=True)
    with pytest.raises(ic.StorageFullError):
        personal.upload(b"a", filename="a.JPG")


def test_refused_and_unexpected(fake, personal):
    fake.fail("records/lookup", 400, {"reason": "no way"})
    with pytest.raises(ic.RefusedError, match="no way") as caught:
        personal.photo(ic.PhotoId("a", "b"))
    assert (caught.value.status, caught.value.operation) == (400, "look up photos")
    fake.fail("records/lookup", 200, "<html>")
    with pytest.raises(ic.UnexpectedAnswerError) as caught:
        personal.photo(ic.PhotoId("a", "b"))
    assert caught.value.status is None


NONSENSE = [
    "", "<html>", "null", "[]", "5", '"text"', {}, {"records": None}, {"records": [None, 5, {}, []]}, {"zones": [{}]},
    {"zones": [{"records": [{"recordName": "\0", "recordType": "CPLAsset"}], "syncToken": 5, "moreComing": "yes"}]},
    {"zones": [{"zoneID": {"zoneName": "PrimarySync"}, "records": [], "syncToken": "", "moreComing": False}]},
    {"webservices": {"ckdatabasews": {"url": "http://example.com"}}, "dsInfo": {"dsid": "1"}},
    {"iteration": 2**64, "salt": "AAAA", "b": "AAAA", "protocol": "s2k", "c": "x"},
    {"iteration": 1, "salt": "", "b": "", "protocol": "\ud7ff", "c": None},
    {"operations": [{"movedRecord": {"recordName": "a.JPG", "serverErrorCode": {}}}]},
    {"uploadUrls": {}, "singleFile": 5, "domainToUse": "\u0000", "isWebAccessAllowed": 1},
    [{"response": {"status": 10**9}}],
]  # fmt: skip


@pytest.mark.parametrize("nonsense", NONSENSE)
def test_whatever_apple_says(fake, icloud, personal, shared, nonsense):
    photo_id = fake.photo("a.JPG")
    calls = {
        "signin/init": lambda: icloud.sign_in(fake.account, fake.password),
        "signin/complete": lambda: icloud.sign_in(fake.account, fake.password),
        "accountLogin": lambda: icloud.sign_in(fake.account, fake.password),
        "validate": icloud.refresh,
        "requestWebAccessState": icloud.web_access,
        "zones/list": icloud.photos.libraries,
        "changes/zone": lambda: next(personal.changes("token")),
        "records/lookup": lambda: personal.photo(photo_id),
        "records/modify": lambda: personal.set_favorite([photo_id]),
        "sharedlibrary/move": lambda: personal.move([photo_id], to=shared),
        "createUploadUrl": lambda: personal.upload(b"a", filename="b.JPG"),
        "bytes": lambda: personal.upload(b"a", filename="b.JPG"),
        "putAsset": lambda: personal.upload(b"a", filename="b.JPG"),
        "uploadStatus": lambda: personal.upload(b"a", filename="b.JPG", wait=0.2),
        "download": lambda: personal.read(photo_id),
    }
    fake.switch(processing_steps=1)
    for operation, call in calls.items():
        fake.fail(operation, 200, nonsense)
        try:
            call()
        except (ic.ICloudError, ValueError):
            pass
        except RuntimeError as error:
            # Signing in succeeded despite the response.
            assert "earlier sign-in" in str(error)
        # The response may have named another account or service.
        fake.sign_in(icloud)
        personal, shared = icloud.photos.libraries()


def test_what_is_no_id_of_a_photo(personal, shared, icloud, tmp_path):
    album = icloud.photos.create_album("Holiday", album_id=ic.new_album_id())
    good = ic.PhotoId("a", "m-a")
    for bad in ("a", ("a", "m-a"), None):
        calls = [
            lambda bad=bad: personal.photo(bad),
            lambda bad=bad: personal.photos([good, bad]),
            lambda bad=bad: personal.attach_raw(bad, b"raw", filename="a.DNG", width=2, height=1),
            lambda bad=bad: personal.copy_raw(bad, to=good),
            lambda bad=bad: personal.copy_raw(good, to=bad),
            lambda bad=bad: personal.download(bad, tmp_path / "a"),
            lambda bad=bad: personal.read(bad),
            lambda bad=bad: personal.move([bad], to=shared),
            lambda bad=bad: personal.set_favorite([bad]),
            lambda bad=bad: personal.delete([bad]),
            lambda bad=bad: album.add([bad]),
            lambda bad=bad: album.remove([bad]),
        ]
        for call in calls:
            with pytest.raises(TypeError, match=f"PhotoId, not {type(bad).__name__}"):
                call()


def test_wrong_arguments_do_no_harm(personal):
    """Invalid arguments to the compiled module raise a Python exception, never a panic."""
    odd = [None, -1, 0, 2**64, 1e400, float("nan"), "", "\udcff", b"", [], {}, object(), ("a", "b"), [("a", "b")]]
    core = personal._inner
    for name, call in inspect.getmembers(core, callable):
        if name.startswith("__"):
            continue
        for count in range(9):
            for value in odd:
                try:
                    call(*[value] * count)
                except Exception as error:  # noqa: BLE001
                    assert type(error).__module__ in {"builtins", "pileus"}, (name, value)
