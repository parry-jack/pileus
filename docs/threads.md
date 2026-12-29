# Threads and asyncio

## Threads

`ICloud` and all objects you get from it are thread-safe. Use at most four parallel transfers. Calls that change a library run one after
another.

`close`, or the end of the `with` block, stops calls that are running in other threads with a `ClosedError`. Ctrl-C stops a
running call.

Join your threads or close the `ICloud` before the program ends. In Python 3.12, a daemon thread that is still uploading from a file
object can crash the interpreter at shutdown.

## asyncio

All calls block, so run them in a thread:

```python
import asyncio
from pileus import Asset, ICloud


async def main() -> None:
    three_at_once = asyncio.Semaphore(3)

    async def fetch(library, photo) -> None:
        async with three_at_once:
            await asyncio.to_thread(library.download, photo.id, f"{photo.id.asset_id}.favorite", overwrite=True)

    with ICloud.open("session.json") as icloud:
        library = await asyncio.to_thread(icloud.photos.personal_library)
        pages = library.changes()
        # The default is needed: StopIteration cannot pass from a thread to a coroutine.
        while page := await asyncio.to_thread(next, pages, None):
            favorites = [change.id for change in page.changes if isinstance(change, Asset) and change.is_favorite]
            photos = await asyncio.to_thread(library.photos, favorites)
            async with asyncio.TaskGroup() as tasks:
                for photo in photos.values():
                    tasks.create_task(fetch(library, photo))


asyncio.run(main())
```

Cancelling a task does not stop its thread, so the transfer continues. To stop it, raise an exception in `progress` or close the
`ICloud`.

## Processes

An `ICloud` cannot be used after a `fork`: in the child, its calls raise `RuntimeError`. Open a new one there. The two
processes don't share [rate limits](errors.md#rate-limits).
