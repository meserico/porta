<p align="center">
  <img src="assets/icon/porta-256.png" width="128" alt="Porta icon" />
</p>

<h1 align="center">Porta</h1>

Porta is a file browser for servers and cloud storage. It runs on Windows, macOS and Linux.

![Porta](assets/screenshots/main.png)

It connects to:

- **Servers**: FTP, FTPS, SFTP, WebDAV, SMB
- **Object storage**: Amazon S3 and compatible services, Google Cloud Storage, Azure Blob
- **Cloud drives**: Google Drive, OneDrive, Dropbox, Nextcloud, ownCloud

Files can be encrypted on your computer before upload. File names are not encrypted, and without the
passphrase the files cannot be recovered.

## Install

Download Porta from the [releases page](https://github.com/meserico/porta/releases).
On Linux, make the AppImage executable (`chmod +x Porta-*.AppImage`) and open it.

## Google Drive, OneDrive and Dropbox

These need an app registered with the provider. Put its client ID (and secret, if there is one) in the
connection:

- **Google**: an OAuth client of type *Desktop app*, with the Drive API enabled
- **Microsoft**: an Entra ID app for *Mobile and desktop*, with redirect URI `http://localhost`
- **Dropbox**: an app key from the App Console

## Languages

Porta speaks 46 languages. To add or change one, put a JSON file in the folder shown in *Settings*,
using [`en-US.json`](crates/porta-core/languages/en-US.json) as a model.

## Development

Porta is written in Rust, with a [Slint](https://slint.dev) interface.

```bash
cargo run -p porta                       # run
PORTA_DEMO=browse cargo run -p porta     # run with sample data
cargo test                               # test
crates/porta-core/tests/servers.py       # test against local servers
site/build.py                            # build the website into site/_site
./porta-cmd.py package                   # build the package of this system
./porta-cmd.py release patch             # publish a new version through GitHub Actions
```

Each script explains its options and requirements in its first lines.

## License

[GPL-3.0](LICENSE). The Inter font is under the [SIL Open Font License](crates/porta/assets/fonts/OFL.txt).

Porta is developed with the help of [Claude](https://claude.com/claude-code).
