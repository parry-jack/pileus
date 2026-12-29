# Sign in

`ICloud.open` keeps the session in a file. You sign in once, and again when the session has ended:

```python
from getpass import getpass
from pileus import CodeChallenge, ICloud, SecurityKeyChallenge
from pileus import SignedOutError, TooManyTriesError, WrongCodeError

with ICloud.open("session.json") as icloud:
    try:
        icloud.refresh()
    except SignedOutError:
        challenge = icloud.sign_in(input("Apple Account: "), getpass())
        if isinstance(challenge, SecurityKeyChallenge):
            raise SystemExit("This account uses a security key: see the example below.")
        if isinstance(challenge, CodeChallenge):
            challenge.request_code()
            while True:
                try:
                    challenge.submit_code(input("Code: "))
                    break
                except WrongCodeError:
                    print("Wrong code.")
                except TooManyTriesError as error:
                    raise SystemExit(str(error)) from None
    print([library.kind for library in icloud.photos.libraries()])
```

`sign_in` returns a challenge, or `None` if Apple asks for no second factor, which is common after the first sign-in.

`refresh` checks the session. A program that runs unattended does not need it: any call raises `SignedOutError` once the session has
ended. After signing in again, get libraries and albums from `icloud.photos` again: earlier objects no longer work.

!!! warning "Don't sign in from a loop"

    Apple locks an account after several wrong passwords or codes. After two wrong ones, Pileus delays each further attempt for
    that account, longer every time. If the delay is more than a minute, it raises `TooManyTriesError` instead.

## Text message

```python
from getpass import getpass
from pileus import CodeChallenge, ICloud

with ICloud.open("session.json") as icloud:
    challenge = icloud.sign_in(input("Apple Account: "), getpass())
    if isinstance(challenge, CodeChallenge):
        phone = challenge.phone_numbers[0]
        challenge.request_sms(phone)
        challenge.submit_sms_code(phone, input(f"Code sent to {phone.masked}: "))
```

## Security key

An account with security keys gets no codes. This example needs the key on USB, and the package installed as `pileus[security-key]`:

```python
from getpass import getpass
from pileus import ICloud, SecurityKeyChallenge
from pileus.security_key import sign

with ICloud.open("session.json") as icloud:
    challenge = icloud.sign_in(input("Apple Account: "), getpass())
    if isinstance(challenge, SecurityKeyChallenge):
        assertion = sign(
            challenge,
            ask_pin=lambda: getpass("PIN of the key: "),  # only called if the key asks for it
            on_touch=lambda: print("Touch your security key."),
        )
        challenge.submit(assertion)
```

To use a key on another machine, send the challenge there yourself: `SecurityKeyChallenge` has the parameters for
`authenticatorGetAssertion` of CTAP2. WebAuthn in a browser does not work, since a browser only signs for the site it shows.

## The session file

**It works like a password**: anyone who can read it is signed in to your account.

- Keep it out of version control, and out of backups that others can read.
- It is created with mode 0600. On Windows, the permissions of the folder apply.
- If others can read or change the file, opening it causes a `SessionExposedWarning`. If it belongs to another user, opening it
  raises `PermissionError`.
- Don't share one file between programs: each would overwrite the other's changes. Let each program sign in by itself.
- If the file cannot be written, calls still return their result, with a `SessionNotSavedWarning`. Later calls try again, and
  `close` raises the error if that fails too.

To end a session, use "Sign Out of All Browsers" in the settings of icloud.com.

To store the session somewhere else, such as in a keyring, use `ICloud(session, on_session_change=…)` with `Session.from_json` and
`Session.to_json`.

!!! warning "Error reporting services"

    Services such as Sentry send your program's local variables along with an error. Don't store the password in a variable, or turn
    this off (`include_local_variables=False` in Sentry).
