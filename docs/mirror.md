# Mirror a library

`changes` lists everything in a library, or with a sync token only what changed since. You can stop this program at any time;
the next run continues where it stopped:

```python
import json
import os
from pathlib import Path
from pileus import Asset, ICloud, Master, PhotoFile, PhotoId, SyncTokenExpiredError

folder, state_file = Path("mirror"), Path("mirror.json")
folder.mkdir(exist_ok=True)


def save(library, photo):
    for file in (PhotoFile.ORIGINAL, PhotoFile.RAW):
        if info := photo.file(file):
            name = Path(photo.filename or "photo")
            if file is PhotoFile.RAW:
                name = name.with_suffix(f".{info.extension or 'raw'}")
            target = folder / f"{photo.id.asset_id} {name}"
            if not target.exists():
                library.download(photo.id, target, file=file)


def mirror(library, state):
    for page in library.changes(state["token"]):
        ids = []
        for change in page.changes:
            if isinstance(change, Asset) and not change.is_deleted:
                ids.append(change.id)
                state["assets"].setdefault(change.id.master_id, {})[change.id.asset_id] = True
            elif isinstance(change, Master):
                # Attaching a RAW changes only the master.
                ids += [PhotoId(asset_id, change.id) for asset_id in state["assets"].get(change.id, ())]
        for photo in library.photos(ids).values():
            save(library, photo)
        # Store the token last, so that an interrupted page is fetched again.
        state["token"] = page.next_token
        unfinished = state_file.with_suffix(".new")
        unfinished.write_text(json.dumps(state))
        os.replace(unfinished, state_file)


with ICloud.open("session.json") as icloud:
    library = icloud.photos.personal_library()
    state = json.loads(state_file.read_text()) if state_file.exists() else {"token": None, "assets": {}}
    try:
        mirror(library, state)
    except SyncTokenExpiredError:
        mirror(library, state | {"token": None})
```

Photos deleted in iCloud stay in the folder.

The Shared Library has its own sync tokens. To mirror both libraries, keep one state per `library.id`.

## Changes

A photo is two records: the `Asset` has what people see and edit, the `Master` has the files. `changes` returns each on its own, and
`library.photos(ids)` returns both together. When a RAW is attached later, only the `Master` changes, so this program
remembers the assets of each master.

- `AlbumInfo`, `AddedToAlbum` and `RemovedFromAlbum`: changes to an album, only in the personal library. See
  [Albums](albums.md#all-albums-and-their-photos).
- `Removed`: the record is gone, for example because the photo was moved to the Shared Library.
- `Unreadable`: Pileus could not parse the record.
- A photo in Recently Deleted is an `Asset` with `is_deleted`. `photos` leaves it out, but `download` still works.

Ignore kinds of change you don't know: later versions may add some.

## File names

`asset_id` and `filename` are safe to use in file names, including on Windows. `asset_id` is unique, `filename` is not. Only the
original has a `filename`. For the RAW and other files, `extension` gives the ending.

## Downloads

`download` writes to a temporary file in the same folder and renames it once the size and fingerprint match. If the program is
killed, a file starting with `.icloud-` can stay behind. You can delete it.

- `read` returns a file as bytes.
- `download` also takes a file object. Don't use what was written until the call has returned: it is checked at the end.
- `fingerprint("IMG_0001.HEIC")` returns the fingerprint of a local file. If it equals `photo.original.fingerprint`, the files are
  identical.
