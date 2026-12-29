# Rust

The Rust library needs Rust 1.93 or later and [Tokio](https://tokio.rs):

```sh
cargo add pileus
```

[Reference on docs.rs](https://docs.rs/pileus)

The other pages also apply to Rust, with these differences:

- You store the session yourself. Apple renews it, so save `ICloud::session` after your calls, including failed ones.
- There is one `Error` type. `Error::kind` says what happened, and `Error::is_transient` whether to repeat the call.
- `upload` does not wait for Apple to process the file. To wait, call `wait` on the job in `UploadOutcome::Created`.
- The Rust library cannot use a security key itself. Pass the parameters in `SecurityKeyChallenge` to a library for CTAP2.

The examples below are in [the repository](https://github.com/parry-jack/pileus). Clone it to run them.

## Sign in

```sh
cargo run --example sign_in   # creates session.json
```

```rust
--8<-- "crates/pileus/examples/sign_in.rs"
```

## Mirror a library

```sh
cargo run --example mirror -- ~/Pictures/iCloud
```

```rust
--8<-- "crates/pileus/examples/mirror.rs"
```

## Upload

```sh
cargo run --example upload -- IMG_0001.JPG IMG_0001.DNG 6000 4000
```

```rust
--8<-- "crates/pileus/examples/upload.rs"
```
