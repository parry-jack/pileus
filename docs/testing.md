# Test your program

`fake-icloud` simulates iCloud with one made-up account. It listens on 127.0.0.1 only and never contacts Apple.

It only simulates what is known about Apple's API, so a program that passes with it can still fail with the real iCloud.

## From Python

Install the program with Cargo, Rust's package manager:

```sh
cargo install --git https://github.com/parry-jack/pileus fake-icloud
```

It is installed in `~/.cargo/bin`, which must be in your `PATH`.

The program prints its URLs as one line of JSON, and exits when its standard input closes:

```python
import base64
import json
import subprocess
import urllib.request
from pileus import CodeChallenge, Endpoints, ICloud

with subprocess.Popen(["fake-icloud"], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as program:
    addresses = json.loads(program.stdout.readline())

    # Add a photo.
    photo = {"library": "PrimarySync", "name": "IMG_0001.HEIC", "bytes": base64.b64encode(b"a photo").decode()}
    urllib.request.urlopen(addresses["control"] + "/photo", json.dumps(photo).encode()).close()

    endpoints = Endpoints(auth=addresses["auth"], setup=addresses["setup"], home=addresses["home"])
    with ICloud(endpoints=endpoints) as icloud:
        challenge = icloud.sign_in("someone@example.com", "correct horse")
        assert isinstance(challenge, CodeChallenge)
        challenge.submit_code("123456")
        for page in icloud.photos.personal_library().changes():
            print(page.changes)

    program.stdin.close()
```

Through the `control` URL, a test can also add other files, make requests fail or lose their responses, end the session, and read
the simulated account's state. See [The simulated iCloud](fake-icloud.md).

## From Rust

`fake-icloud` is not on crates.io, so add it from the repository:

```sh
cargo add --dev fake-icloud --git https://github.com/parry-jack/pileus
cargo add --dev tokio --features macros,rt
```

In a file in `tests/`:

```rust
use fake_icloud::{APPLE_ACCOUNT, CODE, FakeICloud, PASSWORD, PERSONAL};
use pileus::{Endpoints, ICloud, SignIn};

/// Starts a simulated iCloud and signs in.
async fn start() -> (FakeICloud, ICloud) {
    let fake = FakeICloud::start().await;
    let endpoints = Endpoints::default().with_auth(fake.auth_url()).unwrap().with_setup(fake.setup_url()).unwrap();
    let endpoints = endpoints.with_home(fake.home_url()).unwrap();
    let signed_in = ICloud::builder().endpoints(endpoints).sign_in(APPLE_ACCOUNT, PASSWORD).await.unwrap();
    let SignIn::CodeRequired(challenge) = signed_in else { panic!("expected a code challenge") };
    (fake, challenge.submit_code(CODE).await.unwrap())
}

#[tokio::test]
async fn a_photo_has_two_records() {
    let (fake, icloud) = start().await;
    fake.put_photo(PERSONAL, "IMG_0001.HEIC", b"a photo");

    let personal = icloud.photos().personal_library().await.unwrap();
    assert_eq!(personal.changes(None).await.unwrap().changes.len(), 2);

    fake.assert_no_complaints();
}
```

## Isolate tests

`/reset` restores the initial state between tests. Pileus itself remembers rate limits and wrong passwords for each URL and account
until your program exits, so give a test of a long rate limit or a locked account its own `fake-icloud` process, which has other URLs.
