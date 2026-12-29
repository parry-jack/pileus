"""Albums and their photos."""

import pytest

import pileus as ic


def albums(fake):
    return {album["name"]: album["photos"] for album in fake.state["albums"]}


def test_an_album_from_beginning_to_end(fake, icloud):
    mine = [fake.photo(f"{n}.JPG") for n in range(3)]
    ours = fake.photo("ours.JPG", library=fake.shared)
    photos, album_id = icloud.photos, ic.new_album_id()
    assert photos.album(album_id) is None

    album = photos.create_album("Holiday ü", album_id=album_id)
    assert (album.id, album.name) == (album_id, "Holiday ü")
    assert photos.create_album("Another name", album_id=album_id).name == album.name
    found = photos.album(album_id)
    assert found is not None
    assert (found.id, found.name) == (album.id, album.name)
    # Equal across `ICloud` objects of the same account.
    with fake.new(session=icloud.session) as other:
        assert len({album, found, other.photos.album(album_id)}) == 1
    another = photos.create_album("Holiday ü", album_id=ic.new_album_id())
    another.delete()
    assert album != another
    assert album != album_id

    assert album.add([ours, *mine]) is None
    found.add(iter(mine))
    assert albums(fake) == {album.name: ["ours.JPG", "0.JPG", "1.JPG", "2.JPG"]}
    album.remove([mine[0], ic.PhotoId("x", "m-x")])
    album.add([])
    assert albums(fake) == {album.name: ["ours.JPG", "1.JPG", "2.JPG"]}

    album.delete()
    found.delete()
    assert albums(fake) == {}
    assert len(fake.photos()) == 3
    assert photos.album(album_id) is None
    for call in (album.add, album.remove):
        with pytest.raises(ic.NotFoundError):
            call(mine)
    with pytest.raises(ic.AlreadyExistsError):
        photos.create_album("Holiday", album_id=album_id)


def test_what_changes_in_an_album(fake, icloud, personal):
    photo_id, other = fake.photo("0.JPG"), fake.photo("1.JPG", library=fake.shared)
    token = list(personal.changes())[-1].next_token

    def news():
        nonlocal token
        (page,) = personal.changes(token)
        token = page.next_token
        return page.changes

    album = icloud.photos.create_album("Holiday", album_id=ic.new_album_id())
    assert news() == (ic.AlbumInfo(id=album.id, name="Holiday", is_deleted=False),)
    album.add([photo_id, other])
    assert news()[:2] == tuple(ic.AddedToAlbum(album_id=album.id, asset_id=name) for name in ("0.JPG", "1.JPG"))
    assert album.contained([photo_id, other, photo_id, ic.PhotoId("x", "m-x")]) == {photo_id, other}
    album.remove([other])
    assert ic.RemovedFromAlbum(album_id=album.id, asset_id="1.JPG") in news()
    assert album.contained(iter([photo_id, other])) == {photo_id}

    assert album.rename("Käfer") is None
    assert albums(fake) == {"Käfer": ["0.JPG"]}
    assert news() == (ic.AlbumInfo(id=album.id, name="Käfer", is_deleted=False),)
    with pytest.raises(ValueError, match="needs a name"):
        album.rename("")
    album.delete()
    assert news() == (ic.AlbumInfo(id=album.id, name="Käfer", is_deleted=True),)
    for call in (lambda: album.rename("Beetle"), lambda: album.contained([photo_id])):
        with pytest.raises(ic.NotFoundError):
            call()


def test_wrong_albums(fake, icloud):
    for name, album_id in (("", ic.new_album_id()), ("Holiday", ""), ("Holiday", "Holiday")):
        with pytest.raises(ValueError, match="album"):
            icloud.photos.create_album(name, album_id=album_id)
    with pytest.raises(TypeError):
        icloud.photos.create_album("Holiday")
    album = icloud.photos.create_album("Holiday", album_id=ic.new_album_id())
    with pytest.raises(TypeError):
        album.add(fake.photo("a.JPG"))
    assert ic.new_album_id() != ic.new_album_id()


def test_a_lost_answer_makes_no_second_album(fake, icloud):
    album_id = ic.new_album_id()
    fake.lose("records/modify")
    with pytest.raises(ic.TemporaryError) as caught:
        icloud.photos.create_album("Holiday", album_id=album_id)
    assert caught.value.operation == "create an album"
    icloud.photos.create_album("Holiday", album_id=album_id)
    assert albums(fake) == {"Holiday": []}


def test_an_album_belongs_to_a_sign_in(fake, icloud):
    album = icloud.photos.create_album("Holiday", album_id=ic.new_album_id())
    fake.sign_in(icloud)
    with pytest.raises(RuntimeError, match="earlier sign-in"):
        album.add([])
    icloud.photos.album(album.id).add([])
