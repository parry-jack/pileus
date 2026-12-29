# Before you use it

## Risks

- **Apple can change the API at any time.** Pileus uses the private API behind icloud.com and identifies itself as Safari. If
  Apple changes something, calls fail with `UnexpectedAnswerError` or `RefusedError` until Pileus is updated.
- **Apple can suspend an account.** Its terms forbid automated use that disrupts the service. Use Pileus only for your own
  account, or with the consent of its owner, and don't poll more often than you need. `changes` with a sync token costs one
  request if nothing is new.
- **Apple locks an account after several wrong passwords.** Never sign in from a loop or an unattended program.
- **Deleted photos are gone after 30 days.** Until then you can restore them in Photos or on icloud.com, but not with Pileus. Keep
  another copy of photos you cannot lose, and try a new program on a few photos or on [a simulated iCloud](testing.md) first.
- **The session file works like a password.** Anyone who has it is signed in to your account. See
  [The session file](sign-in.md#the-session-file).
- **Signing in with a verification code has not been tested with Apple**, only with a simulated iCloud. Signing in with a security
  key and most other calls have been [tested with a real account](https://github.com/parry-jack/pileus/blob/main/DESIGN.md#tested-with-a-real-account).
  If you sign in with a code, please
  [report whether it worked](https://github.com/parry-jack/pileus/issues/new?template=tested.yml).

## Limits

- To list albums and their photos, a program has to read the whole library once: see
  [All albums and their photos](albums.md#all-albums-and-their-photos). Folders are not supported.
- Titles, which only Photos on a Mac shows, and people are not available.
- Pileus cannot delete photos permanently, only move them to Recently Deleted.
- Uploads go to the personal library. From there you can move them to the Shared Library.
- Accounts registered in mainland China are not supported. Signing in raises `OtherRegionError`.
- With Advanced Data Protection, Pileus can only access your photos after you approve it on one of your devices. The approval ends
  after about an hour.
