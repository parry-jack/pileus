# The simulated iCloud

To install and start `fake-icloud`, see [Test your program](testing.md).

## The account

The Apple Account is `someone@example.com` with the password `correct horse`. The code is `123456`, on the devices and by text
message. Like Apple, it refuses the first attempt of each sign-in, and Pileus retries automatically (`first_try_refused`).

It has two empty libraries: `PrimarySync` (personal) and `SharedSync-1` (the Shared Library).

## Behavior

- A photo named `IMG_0001.HEIC` has the asset id `IMG_0001.HEIC` and the master id `m-IMG_0001.HEIC`, whether a test added it or the
  program uploaded it. If the id is taken, `-2` is appended.
- Uploading a file that is already in the personal library returns the existing photo, even under another file name. If that photo
  was deleted or moved, a new photo is created. While the deleted photo is in Recently Deleted, both share a master, and with it the
  file name and the RAW.
- An uploaded photo is in no library until its processing is done (`processing_steps`).
- Of two concurrent changes, the second is refused. Moves count as changes.
- A photo moved out of the personal library leaves an asset that marks the move. Its master, and photos moved out of the Shared
  Library, are listed in the changes as removed.
- If one photo in a move doesn't exist, none are moved. Moving only that photo fails with `NOT_FOUND`.
- Albums belong to the personal library and can contain photos from both. As at Apple, there are two root folders among them, which have no
  name. Creating a record whose id already exists fails with `CONFLICT`.
- An invalid request gets the status 400 and is recorded in `complaints`. End each test by checking that this list is empty.

## Control interface

The program prints one line: `{"auth": "http://…", "setup": "http://…", "home": "http://…", "control": "http://…"}`. The calls below are
relative to the `control` URL. All except `/state` use `POST`, with JSON in both directions and bytes as Base64. A call without a
result returns `{}`. An invalid call returns 400 and `{"error": "…"}`.

| Call | What it does, with an example body |
| --- | --- |
| `GET /state` | Returns the state described below |
| `/photo` | Adds a photo: `{"library": "PrimarySync", "name": "IMG_0001.HEIC", "bytes": "YSBwaG90bw=="}`. The extension sets the type, and an unknown one is `public.data`. With `"file"` it adds a file to an existing photo: `raw`, `live_video`, `edited` or `edited_video` |
| `/file` | Returns a file as `{"bytes": "cmF3"}`, or null if there is none: `{"library": "PrimarySync", "name": "IMG_0001.HEIC", "file": "raw"}`. `file` defaults to `original` |
| `/change` | Changes fields of a record, as another device would: `{"library": "PrimarySync", "name": "IMG_0001.HEIC", "fields": {"isFavorite": {"value": 1}}}` |
| `/caption` | Sets the caption of a photo, as another device would: `{"library": "PrimarySync", "name": "IMG_0001.HEIC", "caption": "On the beach"}` |
| `/location` | Sets the latitude and longitude of a photo, or removes them with null: `{"library": "PrimarySync", "name": "IMG_0001.HEIC", "location": [-33.8915, 151.2767]}` |
| `/move` | Moves a photo: `{"from": "PrimarySync", "to": "SharedSync-1", "name": "IMG_0001.HEIC"}` |
| `/remove` | Permanently removes a record: `{"library": "PrimarySync", "name": "IMG_0001.HEIC"}` |
| `/record` | Adds any record: `{"library": "PrimarySync", "record": {"recordName": "A", "recordType": "CPLAsset", "fields": {}}}` |
| `/switches` | Sets the given switches and returns all: `{"page_size": 1, "shared_library": "joined"}` |
| `/fail` | Answers the next requests for an operation with this: `{"operation": "putAsset", "times": 2, "status": 503, "headers": {"Retry-After": "1"}, "body": {}}`. `times` defaults to 1 |
| `/lose` | Processes the next requests, but breaks the connection instead of answering: `{"operation": "putAsset", "times": 1}` |
| `/stall` | Leaves the next requests unprocessed and unanswered: `{"operation": "putAsset"}` |
| `/end-sessions` | Ends all sessions. Pileus starts new ones automatically |
| `/sign-out` | Ends all sessions and requires signing in again |
| `/expire-tokens` | Invalidates all sync tokens handed out so far |
| `/sign-with-key` | Signs as the account's security key: `{"authenticator_data": "AQID", "client_data_hash": "…"}` returns `{"signature": "…"}` |
| `/reset` | Restores the initial state. The URLs stay the same |

`/state` returns:

- `complaints`: the invalid requests, described in words
- `requests`: the requested operations in order, and `counts`: the number of requests for each
- `libraries`: the visible `photos` and all `records` of each library, and the `captions` and `locations` by asset id
- `albums`: for example `[{"id": "…", "name": "Holiday", "photos": ["IMG_0001.HEIC"]}]`
- `uploads`: the file names, times and time zones sent with uploads
- `sessions`, `codes_requested` and `texts_sent`: the number of sessions started, the number of codes requested, and the phones that
  were sent a code
- `clashes`: the number of changes refused as concurrent, and `most_uploads`: the highest number of concurrent uploads
- `switches`: the current switches

## Operations

These are the names for `/fail`, `/lose` and `/stall`, and in `requests` and `counts`. Each is the end of a URL path at Apple.

| Action in Pileus | Operations |
| --- | --- |
| Sign in | `auth`, `signin/init`, `signin/complete`, `repair/complete`, `verify/trusteddevice/securitycode`, `verify/phone`, `verify/phone/securitycode`, `verify/security/key`, `2sv/trust` |
| Start or check a session | `accountLogin`, `validate`, `requestWebAccessState` |
| List the libraries | `zones/list` |
| Read changes, photos and albums | `changes/zone`, `records/lookup`, `records/query` |
| Change favorites, captions, locations and albums, delete, attach a RAW | `records/modify` |
| Move to another library | `sharedlibrary/move` |
| Upload | `createUploadUrl` (for a RAW `assets/upload`), then `bytes`, `putAsset` and `uploadStatus` |
| Download | `download` |

`unknown` counts requests for endpoints that don't exist at Apple.

## Switches

A switch stays set until it is changed.

| Switch | Default | What it does |
| --- | --- | --- |
| `security_key` | `false` | The account uses a security key instead of codes |
| `first_try_refused` | `true` | The first attempt of every sign-in is refused |
| `always_second_factor` | `false` | A second factor is always required, even for a trusted program |
| `account_locked` | `false` | The account is locked, even for the correct password |
| `account_id` | `"42"` | The account's `dsid` |
| `hex_password_hash` | `false` | The password is hashed with the variant that some accounts use (`s2k_fo`) |
| `repair_wanted` | `false` | Apple wants to show a notice during sign-in |
| `codes_declined` | `false` | Requests for a new code are refused |
| `right_code_status` | `204` | The status of the response to a correct code. Apple also uses 409 and 412 |
| `factors_as_page` | `false` | The second factor's details come as a web page |
| `other_region` | `null` | The account belongs to another domain, such as `"icloud.com.cn"` |
| `two_digit_years` | `false` | Cookies expire with a two-digit year |
| `web_access` | `true` | "Access iCloud Data on the Web" is on |
| `advanced_data_protection` | `false` | Advanced Data Protection is on |
| `missing_services` | `[]` | Services left out of the response: `ckdatabasews`, `photosupload`, `sharedlibrary` |
| `service_addresses` | `{}` | Replacement URLs for services |
| `shared_library` | `"owned"` | `"joined"` if someone else owns the Shared Library, `"none"` if there is none |
| `no_libraries` | `false` | The account has no iCloud Photos |
| `plain_file_names` | `false` | File names are plain text, for photos added from now on |
| `page_size` | `5` | Records per page of changes |
| `busy_changes` | `0` | This many of the next changes are refused as conflicting with another change |
| `stale_lookups` | `0` | This many of the next lookups are immediately out of date |
| `refused_records` | `{}` | Records that can't be changed or moved, each with its error code: `{"IMG_0001.HEIC": "ACCESS_DENIED"}` |
| `move_refusal` | `null` | The `batchError` in the response to every move, such as `{"serverErrorCode": "QUOTA_EXCEEDED"}`. Nothing is moved |
| `change_ms` | `10` | How long a change takes, in milliseconds |
| `storage_full` | `false` | The account's storage is full |
| `processing_steps` | `0` | How many times a photo is reported as still processing. Setting 0 finishes all pending photos |
| `processing_error` | `null` | Processing of uploaded files fails with this error number |
| `upload_ms` | `30` | The minimum duration of an upload, in milliseconds |
| `upload_fault` | `null` | A fault in every upload: `"wrong_size"`, `"wrong_fingerprint"`, `"unknown_fingerprint"`, `"bare"` (a receipt without size and fingerprint) or `"stalls"` |
| `download_fault` | `null` | A fault in every download: `"ends_early"`, `"short"`, `"other_bytes"`, `"stalls"` or `{"slow": 50}` (milliseconds per tenth of the file) |
