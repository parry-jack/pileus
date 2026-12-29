# Third-party work

Apple's API is undocumented. Pileus is based on what these projects found out. Files with ported code name their source at the top, and
[`licenses/`](licenses/) contains the full licence texts.

| Project | Used for | Licence |
| --- | --- | --- |
| [Fuji](https://github.com/muimidev/fuji), inane.tools | The password proof (`auth/srp.rs`), security keys (`auth/security_key.rs`), and the order of sign-in steps (`auth/mod.rs`) | [MIT](licenses/Fuji.txt) |
| [pyicloud](https://github.com/timlaing/pyicloud), its authors | iCloud Photos responses | [MIT](licenses/pyicloud.txt) |
| [icloudpd](https://github.com/icloud-photos-downloader/icloud_photos_downloader), Nathan Broadbent and others | iCloud Photos responses, and Apple's names for RAW types | [MIT](licenses/icloudpd.txt) |

This project is not affiliated with or endorsed by Apple Inc. iCloud and iCloud Photos are trademarks of Apple Inc.
