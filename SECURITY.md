# Security

## Reporting a vulnerability

Report it privately through [**Report a vulnerability**](https://github.com/parry-jack/pileus/security/advisories/new), not in an issue
or pull request. Only the maintainers can read these reports.

**Never include a session, a password or a photo.** If possible, reproduce the problem with
[the simulated iCloud](https://parry-jack.github.io/pileus/testing/).

Confirmed vulnerabilities are fixed in private, then released with an advisory that credits you if you wish. Only the latest release
receives fixes.

Report vulnerabilities in iCloud itself to [Apple](https://security.apple.com).

## How Pileus handles secrets

- **Password**: never sent or stored. With SRP-6a, Pileus proves to Apple that it knows the password.
- **Session**: signs in without a password or code. The Python package stores it in a file that only its owner can read. The Rust library
  leaves storage to your program.
- **Session file in Python**: a file owned by another user is refused, and access by others causes a warning. Symbolic links of other users
  are not followed. None of this applies on Windows, where the folder's permissions apply.
- **Wrong passwords and codes**: after two, each further attempt is delayed, longer every time. This keeps Apple from locking your account.
  It doesn't protect against attackers.
- **Errors, logs, `Debug` and `repr`** contain no passwords, codes, sessions, tokens, cookies, account names or file URLs. Apple's error
  messages are shown without words that look like an address, a key or an id.
- **Error reports with local variables**, as Sentry sends by default: Pileus keeps no secrets in its own variables when an exception leaves
  it. Your program's variables are up to you, so don't keep the password in one, or turn that option off.
- **Security keys** only sign for Apple's domains.
- **Connections** only go to Apple's domains, encrypted, whatever URL a response contains. Cookies are only sent to their own hosts and
  never with downloads. Redirects are not followed. A proxy set in the environment (`HTTPS_PROXY`) is used, and sees only host names.

## Known limits

- Other programs of the same user can read the session file and the process's memory.
- Copies of the password in your program, tokens, cookies, codes, and values left on the stack are not erased. After a wrong PIN for a
  security key, `python-fido2` keeps the PIN in a local variable.
- Pileus trusts its own list of certificates (`webpki-roots`), not the system's. They are the only proof that a server is Apple's: the
  server doesn't prove that it knows the password.
- The owner of the session file is checked, but not the owners of the folders above it.
- If Pileus panics, Rust prints the location in the code to standard error. Python raises a `RuntimeError`.
