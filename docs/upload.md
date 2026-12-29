# Upload

## A picture and its RAW

Upload the picture first, then attach the RAW to it:

```python
from pathlib import Path
from pileus import ICloud, PhotoId

sent = Path("IMG_0001.photo")  # stores the id of the photo

with ICloud.open("session.json") as icloud:
    personal, shared = icloud.photos.personal_library(), icloud.photos.shared_library()
    if sent.exists():
        photo_id = PhotoId(*sent.read_text().split())
    else:
        photo_id = personal.upload("IMG_0001.JPG").photo_id
        unfinished = sent.with_suffix(".new")
        unfinished.write_text(f"{photo_id.asset_id} {photo_id.master_id}")
        unfinished.replace(sent)
    if shared and shared.photo(photo_id):
        print("Already in the Shared Library.")
    else:
        personal.attach_raw(photo_id, "IMG_0001.DNG", width=6000, height=4000)
        if shared:
            personal.move([photo_id], to=shared)  # the RAW moves with it
```

`width` and `height` are those of the sensor: the longer side is the width, even for a portrait photo. For most RAWs
`exiftool -ImageSize IMG_0001.DNG` shows them. Pileus does not check them.

If the RAW is already in iCloud as a photo of its own, `copy_raw` copies it to the picture.

## Uploading a file again

Uploading a file twice does not create a second photo, even under another name. `created` is `False` the second time.

!!! warning "Apple only checks the personal library"

    Once the photo has been moved or deleted, uploading the file again creates a second photo. That is why the example stores the id.

Before you delete your only other copy of a file, check with `photo` that one of the libraries has it.

Store the two parts of a `PhotoId` as text, as above. A pickled `PhotoId` may not load in a later version.

## Sources and progress

`source` is a path, bytes or a file object. After an error, a file object is back at its start position, so you can repeat the call.
A pipe has to be opened again.

`progress` is called about ten times a second with the bytes sent and the total. Raise an exception in it to stop the transfer:

```python
from datetime import datetime
from zoneinfo import ZoneInfo
from pileus import ICloud


def progress(done: int, total: int) -> None:
    if total:
        print(f"{done / total:.0%}")


with ICloud.open("session.json") as icloud:
    personal = icloud.photos.personal_library()
    taken = datetime(2026, 7, 1, 12, 0, tzinfo=ZoneInfo("Asia/Kolkata"))
    with open("IMG_0002.JPG", "rb") as file:
        result = personal.upload(file, filename="IMG_0002.JPG", modified_at=taken, progress=progress)
    print("new" if result.created else "already there")
```

On Windows, `ZoneInfo` needs `pip install tzdata`.

`modified_at` is only used if the picture has no date of its own. If it has a date without a time zone, Apple reads it as UTC. Set
`OffsetTimeOriginal` in the EXIF data before the upload if the time matters.

## Processing time

After the upload, Apple turns the file into a photo. This takes seconds for a picture and longer for a video. `upload` waits up to
`wait` seconds for it (default 300) and then raises `ProcessingTimeoutError`, which has the `photo_id`. With `wait=0` it returns at
once, and `photo` finds the photo once it is ready.
