"""The public names, signatures and docstrings."""

import dataclasses
import enum
import inspect
import weakref

import pytest

import pileus as ic
from pileus import security_key

SIGNATURES = {
    ic.ICloud: "(session=None, *, timeout=60.0, on_session_change=None, endpoints=None)",
    ic.ICloud.open: "(path, *, timeout=60.0, endpoints=None)",
    ic.ICloud.sign_in: "(self, apple_account, password)",
    ic.CodeChallenge.submit_sms_code: "(self, phone, code)",
    ic.Library.changes: "(self, since=None)",
    ic.Library.upload: "(self, source, *, filename=None, size=None, modified_at=None, time_zone=None, wait=300.0, "
    "progress=None)",
    ic.Library.attach_raw: "(self, photo_id, source, *, width, height, type_id=None, filename=None, size=None, "
    "progress=None)",
    ic.Library.copy_raw: "(self, source, *, to)",
    ic.Library.download: "(self, photo_id, to, *, file=ORIGINAL, overwrite=False, progress=None)",
    ic.Library.read: "(self, photo_id, *, file=ORIGINAL)",
    ic.Library.move: "(self, photo_ids, *, to)",
    ic.Library.set_favorite: "(self, photo_ids, *, favorite=True)",
    ic.Library.set_captions: "(self, captions)",
    ic.Library.set_locations: "(self, locations)",
    ic.Photos.create_album: "(self, name, *, album_id)",
    ic.Photos.album: "(self, album_id)",
    ic.Album.add: "(self, photo_ids)",
    ic.Album.remove: "(self, photo_ids)",
    ic.Album.contained: "(self, photo_ids)",
    ic.Album.rename: "(self, name)",
    ic.fingerprint: "(source)",
    ic.new_album_id: "()",
    security_key.sign: "(challenge, *, ask_pin=None, on_touch=None, timeout=60.0)",
}


@pytest.mark.parametrize("call", SIGNATURES)
def test_signatures(call):
    signature = inspect.signature(call)
    bare = [parameter.replace(annotation=inspect.Parameter.empty) for parameter in signature.parameters.values()]
    text = str(inspect.Signature(bare)).replace(repr(ic.PhotoFile.ORIGINAL), "ORIGINAL")
    assert text == SIGNATURES[call]
    assert all(p.annotation is not p.empty for p in signature.parameters.values() if p.name != "self")


def test_all_that_is_public():
    assert ic.__all__ == sorted(ic.__all__)
    public = {name for name, value in vars(ic).items() if not name.startswith("_") and not inspect.ismodule(value)}
    assert public == set(ic.__all__)
    for name in ic.__all__:
        thing = getattr(ic, name)
        if not isinstance(thing, type):
            continue
        assert thing.__module__ == "pileus"
        assert thing.__doc__, name
        for member, value in vars(thing).items():
            if not member.startswith("_") and (inspect.isfunction(value) or isinstance(value, property)):
                assert value.__doc__, f"{name}.{member}"


def test_what_only_calls_can_make(icloud, personal):
    album = icloud.photos.create_album("Holiday", album_id=ic.new_album_id())
    for handle in (icloud.photos, personal, album):
        assert weakref.ref(handle)() is handle
        with pytest.raises(TypeError, match="are returned by calls"):
            type(handle)()


def test_values():
    values = [thing for name in ic.__all__ if dataclasses.is_dataclass(thing := getattr(ic, name))]
    assert len(values) == 16
    for value in values:
        assert value.__dataclass_params__.frozen, value
        assert "__slots__" in vars(value), value
        # Keyword-only fields allow adding others later.
        assert all(field.kw_only for field in dataclasses.fields(value)) is (value is not ic.PhotoId), value
    enums = [thing for name in ic.__all__ if isinstance(thing := getattr(ic, name), enum.EnumType)]
    assert len(enums) == 4
    assert all(issubclass(one, enum.StrEnum) for one in enums)
