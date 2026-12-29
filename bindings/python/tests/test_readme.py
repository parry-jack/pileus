"""Runs all examples in the README and the documentation against the simulated iCloud."""

import builtins
import getpass
import json
import os
import re
import runpy
from pathlib import Path

import pytest

import pileus as ic

from .conftest import HERE, WORKSPACE


def examples(path: Path) -> list[str]:
    return re.findall(r"^```python\n(.*?)^```$", path.read_text(encoding="utf-8"), re.DOTALL | re.MULTILINE)


README = examples(HERE.parent / "README.md")
PAGES = {page.stem: examples(page) for page in sorted((WORKSPACE / "docs").glob("*.md"))}


@pytest.fixture
def at_home(fake, tmp_path, monkeypatch):
    """A folder with photos and no session, in which `ICloud.open` uses the simulated iCloud."""
    monkeypatch.chdir(tmp_path)
    Path("IMG_0001.JPG").write_bytes(b"a picture")
    Path("IMG_0001.DNG").write_bytes(b"its raw")
    Path("IMG_0002.JPG").write_bytes(b"another picture")
    Path("IMG_0003.JPG").write_bytes(b"a third picture")
    opened = ic.ICloud.open
    monkeypatch.setattr(ic.ICloud, "open", lambda path, **more: opened(path, endpoints=fake.endpoints, **more))
    answers = {"Apple Account: ": fake.account, "Code: ": fake.code}
    codes = iter(["000000"])

    def ask(prompt=""):
        # Enter a wrong code first if the example handles it.
        if prompt == "Code: " and fake.wrong_first:
            return next(codes, fake.code)
        return answers.get(prompt, fake.code)

    monkeypatch.setattr(builtins, "input", ask)
    monkeypatch.setattr(getpass, "getpass", lambda prompt="": fake.password)
    fake.wrong_first = False
    fake.photo("IMG_0001.HEIC", b"a photo")
    fake.photo("IMG_0001.HEIC", b"a raw", file="raw")
    fake.photo("IMG_0002.HEIC", b"a second photo")
    return tmp_path


def run(code, folder):
    (folder / "example.py").write_text(code)
    runpy.run_path(str(folder / "example.py"), run_name="__main__")


@pytest.fixture
def signed_in(at_home, fake):
    with ic.ICloud.open("session.json") as icloud:
        fake.sign_in(icloud)
    return at_home


def test_none_is_forgotten():
    # Update these numbers and add a test when adding an example.
    numbers = {"index": 1, "sign-in": 3, "mirror": 1, "upload": 2, "albums": 4, "errors": 1, "threads": 1, "testing": 1}
    assert {page: len(found) for page, found in PAGES.items() if found} == numbers
    assert len(README) == 2


def test_the_reference_has_everything():
    names = re.findall(
        r"^::: pileus\.(.+)$", (WORKSPACE / "docs/reference.md").read_text(encoding="utf-8"), re.MULTILINE
    )
    assert sorted(names) == sorted([*ic.__all__, "security_key.sign"])


def test_the_page_about_the_fake_has_everything(fake):
    page = (WORKSPACE / "docs/fake-icloud.md").read_text(encoding="utf-8")
    source = (WORKSPACE / "crates/fake-icloud/src/control.rs").read_text(encoding="utf-8")
    calls = re.findall(r'^\s*\.route\("(/[^"]+)"', source, re.MULTILINE)
    assert len(calls) > 10
    assert sorted(re.findall(r"^\| `(?:GET )?(/[^`]+)`", page, re.MULTILINE)) == sorted(calls)

    # The table lists the defaults. The fixture changes some of them, so reset first.
    fake.ask("reset")
    rows = re.findall(r"^\| `(\w+)` \| `(.+?)` \|", page, re.MULTILINE)
    assert {name: json.loads(value) for name, value in rows} == fake.state["switches"]
    for name in fake.state.keys() - {"switches"}:
        assert f"`{name}`" in page, name

    source = (WORKSPACE / "crates/fake-icloud/src/server.rs").read_text(encoding="utf-8")
    operations = re.findall(r'^    "(.+)",$', source[source.index("pub const OPERATIONS") :], re.MULTILINE)
    assert len(operations) == 26
    listed = page[page.index("## Operations") : page.index("## Switches")]
    for operation in operations:
        assert operation == "control" or f"`{operation}`" in listed, operation


def test_the_page_about_tests_shows_a_test_that_runs():
    page = (WORKSPACE / "docs/testing.md").read_text(encoding="utf-8")
    (shown,) = re.findall(r"^```rust\n(.*?)^```$", page, re.DOTALL | re.MULTILINE)
    header, test = (WORKSPACE / "crates/pileus/tests/from_the_docs.rs").read_text(encoding="utf-8").split("\n\n", 1)
    assert header.startswith("//! ")
    assert shown == test


def test_errors_have_the_names_they_have():
    pages = [WORKSPACE / "DESIGN.md", WORKSPACE / "README.md", HERE.parent / "README.md"]
    pages += [*(WORKSPACE / "docs").glob("*.md"), *(HERE.parent / "python/pileus").glob("*.py")]
    count = 0
    for page in pages:
        for name in re.findall(r"`([A-Z]\w+(?:Error|Warning))\b", page.read_text(encoding="utf-8")):
            count += 1
            assert name in ic.__all__ or hasattr(builtins, name), (page.name, name)
    assert count > 100


def test_the_readme(fake, at_home, capsys):
    run(README[0], at_home)
    run(README[1], at_home)
    assert capsys.readouterr().out.splitlines()[0].endswith("IMG_0001.HEIC with a RAW")
    assert fake.file("IMG_0001.JPG", "raw") == b"its raw"


def test_the_readme_with_a_security_key(fake, at_home):
    fake.switch(security_key=True)
    with pytest.raises(SystemExit, match="security key"):
        run(README[0], at_home)


def test_the_first_page(fake, signed_in):
    run(PAGES["index"][0], signed_in)
    assert fake.state["libraries"][fake.personal]["captions"] == {"IMG_0001.JPG": "On the beach"}


def test_sign_in(fake, at_home, capsys):
    fake.wrong_first = True
    run(PAGES["sign-in"][0], at_home)
    assert "Wrong code." in capsys.readouterr().out
    assert ic.Session.load("session.json").apple_account == fake.account
    # The example only asks for a password without a valid session.
    run(PAGES["sign-in"][0], at_home)
    assert fake.count("signin/complete") == 1
    fake.ask("sign-out")
    run(PAGES["sign-in"][0], at_home)
    assert fake.count("signin/complete") == 2


def test_sign_in_with_too_many_wrong_codes(at_home, monkeypatch):
    def refuse(self, code):
        raise ic.TooManyTriesError("the next one can be made in 80 s", retry_after=80)

    monkeypatch.setattr(ic.CodeChallenge, "submit_code", refuse)
    with pytest.raises(SystemExit, match="80 s"):
        run(PAGES["sign-in"][0], at_home)


def test_sign_in_wants_a_key(fake, at_home):
    fake.switch(security_key=True)
    with pytest.raises(SystemExit, match="see the example below"):
        run(PAGES["sign-in"][0], at_home)


def test_text_message(fake, at_home):
    run(PAGES["sign-in"][1], at_home)
    assert Path("session.json").exists()


def test_security_key(fake, at_home, monkeypatch, capsys):
    from fido2.hid import CtapHidDevice

    from .test_security_key import Key

    monkeypatch.setattr(CtapHidDevice, "list_devices", classmethod(lambda _: iter([Key(fake)])))
    fake.switch(security_key=True)
    run(PAGES["sign-in"][2], at_home)
    assert "Touch your security key" in capsys.readouterr().out
    assert Path("session.json").exists()


def test_mirror(fake, signed_in):
    run(PAGES["mirror"][0], signed_in)
    files = {
        "IMG_0001.HEIC IMG_0001.HEIC": b"a photo",
        "IMG_0001.HEIC IMG_0001.dng": b"a raw",
        "IMG_0002.HEIC IMG_0002.HEIC": b"a second photo",
    }
    assert {path.name: path.read_bytes() for path in Path("mirror").iterdir()} == files
    fetched = fake.count("download")
    fake.photo("IMG_0003.HEIC")
    run(PAGES["mirror"][0], signed_in)
    assert fake.count("download") == fetched + 1
    fake.ask("expire-tokens")
    run(PAGES["mirror"][0], signed_in)
    assert fake.count("download") == fetched + 1
    assert len(os.listdir("mirror")) == 4
    # Attaching a RAW only changes the master.
    with ic.ICloud.open("session.json") as icloud:
        personal = icloud.photos.personal_library()
        personal.attach_raw(ic.PhotoId("IMG_0002.HEIC", "m-IMG_0002.HEIC"), "IMG_0001.DNG", width=2, height=1)
    run(PAGES["mirror"][0], signed_in)
    assert Path("mirror/IMG_0002.HEIC IMG_0002.dng").read_bytes() == b"its raw"
    assert fake.count("download") == fetched + 2


def test_upload(fake, signed_in, capsys):
    run(PAGES["upload"][0], signed_in)
    assert fake.file("IMG_0001.JPG", "raw", fake.shared) == b"its raw"
    assert capsys.readouterr().out == ""
    run(PAGES["upload"][0], signed_in)
    assert "Already" in capsys.readouterr().out
    assert fake.photos(fake.shared) == ["IMG_0001.JPG"]


def test_albums(fake, signed_in, capsys):
    # Later examples continue from earlier ones.
    run(PAGES["upload"][0], signed_in)
    run(PAGES["albums"][0], signed_in)
    (album,) = fake.state["albums"]
    assert (album["name"], album["photos"]) == ("Holiday", ["IMG_0001.JPG"])
    capsys.readouterr()
    run(PAGES["albums"][1], signed_in)
    assert capsys.readouterr().out == "Holiday has 1 photos\n"


def test_captions_and_locations(fake, signed_in):
    photo = fake.photo("IMG_0001.HEIC", library=fake.shared)
    Path("IMG_0001.photo").write_text(f"{photo.asset_id} {photo.master_id}")
    run(PAGES["albums"][2], signed_in)
    library = fake.state["libraries"][fake.shared]
    assert library["captions"] == {"IMG_0001.HEIC": "On the beach"}
    assert library["locations"] == {"IMG_0001.HEIC": [-33.8915, 151.2767]}


def test_progress(fake, signed_in, capsys):
    run(PAGES["upload"][1], signed_in)
    assert capsys.readouterr().out.endswith("100%\nnew\n")
    (upload,) = fake.state["uploads"]
    assert upload["time_zone"] == "Asia/Kolkata"


def test_several(fake, signed_in, capsys):
    for name in ("IMG_0001.HEIC", "IMG_0002.HEIC"):
        photo = fake.photo(name, library=fake.shared)
        Path(f"{name}.photo").write_text(f"{photo.asset_id} {photo.master_id}")
    fake.switch(refused_records={"IMG_0002.HEIC": "ACCESS_DENIED"})
    run(PAGES["albums"][3], signed_in)
    assert capsys.readouterr().out.startswith("IMG_0002.HEIC ")


def test_trying_again(fake, signed_in, capsys):
    fake.fail("putAsset", 503, Retry_After="0")
    fake.lose("putAsset")
    import time

    run(PAGES["errors"][0].replace("import time\n", "import time\ntime.sleep = lambda _: None\n"), signed_in)
    assert "IMG_0003.JPG" in capsys.readouterr().out
    assert fake.count("putAsset") == 3
    assert time


def test_asyncio(fake, signed_in):
    fake.ask("switches", {"page_size": 1})
    fake.ask("change", {"library": fake.personal, "name": "IMG_0002.HEIC", "fields": {"isFavorite": {"value": 1}}})
    run(PAGES["threads"][0], signed_in)
    assert [path.name for path in Path().glob("*.favorite")] == ["IMG_0002.HEIC.favorite"]
    assert Path("IMG_0002.HEIC.favorite").read_bytes() == b"a second photo"


def test_the_page_about_tests(fake_program, tmp_path, monkeypatch, capsys):
    monkeypatch.setenv("PATH", f"{fake_program.parent}{os.pathsep}{os.environ['PATH']}")
    run(PAGES["testing"][0], tmp_path)
    assert capsys.readouterr().out.count("IMG_0001.HEIC") >= 2
