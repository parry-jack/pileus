# Albums, favorites and captions

## Albums

You choose the id of an album, so repeating the call does not create a second one. This example adds the photo from
[Upload](upload.md):

```python
from pathlib import Path
from pileus import ICloud, PhotoId, new_album_id

photo_id = PhotoId(*Path("IMG_0001.photo").read_text().split())
album_id = new_album_id()  # store it to find the album again

with ICloud.open("session.json") as icloud:
    album = icloud.photos.create_album("Holiday", album_id=album_id)
    album.add([photo_id])
```

`icloud.photos.album(album_id)` finds it again. `album.remove` and `album.delete` leave the photos in their library. An album can
hold photos of both libraries, but is only visible to your account.

### All albums and their photos

`changes` of the personal library includes the albums. Without a sync token it reads the whole library, so store the `next_token` of the
last page and [continue from there](mirror.md):

```python
from pileus import AddedToAlbum, AlbumInfo, ICloud

names, photos = {}, {}

with ICloud.open("session.json") as icloud:
    for page in icloud.photos.personal_library().changes():
        for change in page.changes:
            if isinstance(change, AlbumInfo) and not change.is_deleted:
                names[change.id] = change.name
            elif isinstance(change, AddedToAlbum):
                photos.setdefault(change.album_id, []).append(change.asset_id)

for album_id, name in names.items():
    print(name, "has", len(photos.get(album_id, ())), "photos")
```

On later runs, with a sync token:

- A photo removed from an album is a `RemovedFromAlbum`.
- An `AlbumInfo` is also returned if only the album's photos changed. Compare the name to notice a rename.
- A deleted album is an `AlbumInfo` with `is_deleted`. Its photos are not listed.

`album.contained(photo_ids)` returns which of some photos are in an album, without reading the library.

## Captions and locations

`caption` and `location` of a `Photo` or an `Asset` are the ones shown in Photos. To set them:

```python
from pathlib import Path
from pileus import ICloud, Location, PhotoId

photo_id = PhotoId(*Path("IMG_0001.photo").read_text().split())

with ICloud.open("session.json") as icloud:
    library = icloud.photos.shared_library() or icloud.photos.personal_library()
    library.set_captions({photo_id: "On the beach"})
    library.set_locations({photo_id: Location(latitude=-33.8915, longitude=151.2767)})
```

An empty caption removes the caption, and `None` removes the location. A new location replaces everything that the camera recorded,
including the altitude. The file itself does not change: `download` returns the original with its own location.

## Several photos at once

`move`, `set_favorite`, `set_captions`, `set_locations` and `delete` take several photos. If some of them fail, they raise a
`PartialError`, and the others are done. If all fail for the same reason, they raise that error.

```python
from pathlib import Path
from pileus import ICloud, PartialError, PhotoId

ids = [PhotoId(*file.read_text().split()) for file in sorted(Path().glob("*.photo"))]

with ICloud.open("session.json") as icloud:
    library = icloud.photos.shared_library() or icloud.photos.personal_library()
    try:
        library.set_favorite(ids)
    except PartialError as error:
        for photo_id, reason in error.failed.items():
            print(photo_id.asset_id, reason)
```

If `error.is_temporary` is true, repeat the call to do the rest.

Changes in a Shared Library are visible to everyone in it, including favorites, captions and locations.
