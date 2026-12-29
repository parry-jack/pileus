# Contributing

Bug reports and changes are welcome. For anything larger than a bug fix, please open an issue first.

**Never include account data in an issue, test or commit**: no sessions, no file names or record ids, and no responses from Apple that you
haven't checked line by line. Reproduce problems with made-up photos.

## Build and test

You need [Rust](https://rustup.rs) and [uv](https://docs.astral.sh/uv). This installs everything else and runs all checks:

```sh
ci/check.sh
```

The tests run against [`fake-icloud`](crates/fake-icloud) and need no Apple Account. **Nothing in this repository may contact Apple
automatically.** If only a real account can answer a question, test it by hand with your own, and record the result in
[`DESIGN.md`](DESIGN.md#tested-with-a-real-account).

After the first run, you can run single parts:

```sh
cargo test -p pileus --test it albums        # Rust
cd bindings/python
uv run --no-sync maturin develop             # after every change in Rust
uv run --no-sync pytest tests/test_albums.py # Python
```

`ci/coverage.sh report` shows untested lines, and `ci/site.sh` builds the documentation in `site/`.

## Requirements for a change

- **A test that fails without the change.** If the change depends on how Apple behaves, `fake-icloud` must behave the same way. It shares no
  code with the library, so that a shared mistake can't go unnoticed.
- **Documentation**: doc comments, a page in `docs/` if users are affected, and `DESIGN.md` if it changes behavior described there. All
  examples run as tests.
- **Rust and Python**, if the change adds a feature.
- **No new dependencies without a good reason.** Each one could read the session.
- **A pull request title in the format of [conventional commits](https://www.conventionalcommits.org).** Pull requests are squashed into one
  commit with this title, which determines the next version and appears in the changelog, so write it for users:

  | Title | Changelog | Next version (before 1.0) |
  | --- | --- | --- |
  | `fix: keep a rate limit after a refresh` | Fixed | 0.1.3 → 0.1.4 |
  | `feat(python): rename albums` | Added | 0.1.3 → 0.1.4 |
  | `feat!: require a file name for downloads` | Breaking changes | 0.1.3 → 0.2.0 |
  | `docs`, `test`, `refactor`, `perf`, `build`, `ci`, `chore`, `revert` | only `perf` and `revert` | 0.1.4, or none |

  Mark breaking changes with an exclamation mark. CI detects most that lack it.

A code owner reviews every change, and all checks must pass. CI only runs the jobs that the changed files can affect, as listed in
[`ci/changes.py`](ci/changes.py). To run all of them on a branch: `gh workflow run ci.yml --ref BRANCH`.

By contributing, you agree to license your work under LGPL-3.0-or-later and confirm that you have the right to do so. If your change is based
on someone else's work, add them to [`THIRD_PARTY.md`](THIRD_PARTY.md).

## Dependencies

`Cargo.lock` and `bindings/python/uv.lock` pin every package by checksum. Python packages must be at least a week old. Dependabot proposes
updates ten days after their release.

### GitHub Actions

Workflows may only use the actions in [`ci/actions.txt`](ci/actions.txt), pinned by commit. `ci/actions.py` enforces this, so a Dependabot
update fails until someone has reviewed the new version:

1. Check that the commit is on the default branch of the action's own repository, has a verified signature, and is the one its release tag
   points to. GitHub also serves commits of forks under the original's URL, so the hash alone doesn't prove its origin.
2. Read the changes since the previous version at `https://github.com/NAME/compare/OLD...NEW`. Look for new URLs, started programs, and what
   happens to tokens.
3. GitHub runs the compiled file in `dist/`. Rebuild it from that commit in a container without network access after
   `npm ci --ignore-scripts`. The result must be identical.
4. Add the version, commit and date to the list. `python3 ci/actions.py --fetch` prints the sha256.

### Tools

`uv`, `git-cliff` and the other tools are pinned by sha256 in [`ci/tools.txt`](ci/tools.txt). For an update, choose a version that is at least a
week old, and compare the sha256 with the one the project publishes, or verify the release's attestation (`gh attestation verify`).
