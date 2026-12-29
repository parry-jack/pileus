# Releasing

The Rust crate and the Python package share a version and are published together. A release needs a signed tag, and a maintainer's approval of
the workflow run that built it.

## Each release

1. A workflow keeps a pull request named "chore: release …" up to date, with the version and changelog derived from the merged pull request
   titles. Edit the changelog if needed. Its checks only start after you select "Approve workflows to run".
2. Merge it and wait until CI has passed on `main`.
3. Push a signed tag for that commit:

   ```sh
   git switch main && git pull
   git tag --sign v0.2.0 --message v0.2.0
   git push origin v0.2.0
   ```

4. The workflow "Release" builds and tests all packages, then waits for approval. Inspect the artifact `release` if you like, and approve the
   environment `release`.
5. The workflow publishes to crates.io, PyPI and GitHub, with an attestation for each file. To verify one:
   `gh attestation verify FILE --repo parry-jack/pileus`.

If a publishing step fails, rerun the failed jobs. A published version can't be replaced: if it is broken, yank it on crates.io (`cargo yank`)
and PyPI, and release the next one.

## Before the first release

If the repository moves to another account, `git grep -l parry-jack` lists the files to change.

1. Create a private repository on GitHub, push `main`, start CI with `gh workflow run ci.yml`, and check that it passes.
2. Apply the settings with `python3 ci/settings.py parry-jack/pileus`. It lists those that need a public repository. While the repository is
   private, the workflows publish neither releases nor the documentation site, because the site would be public. A push to `main` doesn't
   start CI either, so merge the pull request with the release after step 3.
3. Make the repository public and run the script again **immediately**. `--check` compares the settings without changing them.
4. In the environment `release`, turn off "Allow administrators to bypass configured protection rules". There is no API for this setting.
5. Require two-factor authentication for everyone who can write to the repository, PyPI or crates.io, preferably with a security key. Add your
   signing key to your GitHub account.
6. On PyPI, add a [pending publisher](https://docs.pypi.org/trusted-publishers/creating-a-project-through-oidc/): project `pileus`,
   owner `parry-jack`, repository `pileus`, workflow `release.yml`, environment `release`. It expires after 30 days and doesn't reserve the
   name, so add it shortly before the release.
7. Remove `publish = false` from `Cargo.toml` and "Private :: Do Not Upload" from `bindings/python/pyproject.toml`. Add `publish = false` to
   `crates/fake-icloud/Cargo.toml`.
8. crates.io only accepts trusted publishing for existing crates. Publish the first version by hand with `cargo publish -p pileus` from the
   tagged commit, using a token limited to publishing new crates, and revoke it afterwards. Then configure
   [trusted publishing](https://crates.io/docs/trusted-publishing) with the same names as on PyPI, disable publishing with tokens, and run the
   workflow for the same tag. It skips the crate and publishes the rest.
