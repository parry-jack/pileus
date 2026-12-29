"""Albums."""

from collections.abc import Iterable

from . import _core
from ._types import Handle, PhotoId, record_names


def new_album_id() -> str:
    """Generate an id for `Photos.create_album`. Store it before you create the album."""
    return _core.new_album_id()


class Album(Handle[_core.Album]):
    """An album, from `Photos.create_album` or `Photos.album`.

    An album can hold photos of both libraries. It belongs to the personal library, so others in a Shared Library do not
    see it. Two objects are equal if they are the same album of the same account.
    """

    __slots__ = ()

    @property
    def id(self) -> str:
        """The id to pass to `Photos.album`. It never changes."""
        return self._inner.id

    @property
    def name(self) -> str | None:
        """The name when this object was created. None if it could not be read."""
        return self._inner.name

    def add(self, photo_ids: Iterable[PhotoId]) -> None:
        """Add photos of either library. Photos that are already in the album keep their place.

        This does not check whether the photos exist. Raises `NotFoundError` if the album is gone.

        Photos are sent in groups of 100. After an error, the groups before it are in the album; repeat the call to add
        the rest.
        """
        self._run(self._inner.add, record_names(photo_ids))

    def remove(self, photo_ids: Iterable[PhotoId]) -> None:
        """Remove photos from the album. They stay in their library. Raises the errors of `add`."""
        self._run(self._inner.remove, record_names(photo_ids))

    def contained(self, photo_ids: Iterable[PhotoId]) -> set[PhotoId]:
        """Return those of the photos that are in the album. Raises `NotFoundError` if the album is gone."""
        photo_ids = list(photo_ids)
        return {photo_ids[place] for place in self._run(self._inner.contained, record_names(photo_ids))}

    def rename(self, name: str) -> None:
        """Rename the album. `name` of this object stays the same. Raises `NotFoundError` if the album is gone."""
        self._run(self._inner.rename, name)

    def delete(self) -> None:
        """Delete the album. Its photos stay in their libraries. Does nothing if the album is already gone."""
        self._run(self._inner.delete)

    def __eq__(self, other: object) -> bool:
        return self._inner == other._inner if isinstance(other, Album) else NotImplemented

    def __hash__(self) -> int:
        return hash(self._inner)

    def __repr__(self) -> str:
        # Not the name, which is private.
        return f"<Album id={self.id!r}>"
