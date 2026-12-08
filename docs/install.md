# Install marco

Download desktop installers and CLI archives from [GitHub Releases](https://github.com/Ka1Thakkar/marco/releases). Choose a published release; drafts are incomplete or awaiting review.

## Channels

- **Beta** (`X.Y.Z-beta.N`) is built daily from `foundation` when its commit changes. It is a GitHub prerelease and is never marked latest.
- **Stable** (`X.Y.Z`) rebuilds the exact commit of a published beta. The release stays a draft until the maintainer reviews and publishes it.

Updates are manual: download and install a newer release from your chosen channel. An in-app updater is future work. Tauri's updater uses minisign keys; Leaflogue's Ed25519 PEM keys are not compatible.

## Choose a download

Replace `VERSION` below with the release version, without its leading `v`.

| Computer | Desktop assets | CLI archive |
| --- | --- | --- |
| Apple Silicon Mac | `marco-desktop-VERSION-aarch64-apple-darwin.dmg` or `.app.tar.gz` | `marco-VERSION-aarch64-apple-darwin.tar.gz` |
| Intel Mac | `marco-desktop-VERSION-x86_64-apple-darwin.dmg` or `.app.tar.gz` | `marco-VERSION-x86_64-apple-darwin.tar.gz` |
| Windows x64 | `marco-desktop-VERSION-x86_64-pc-windows-msvc-setup.exe` | `marco-VERSION-x86_64-pc-windows-msvc.zip` |
| Linux x64 | `marco-desktop-VERSION-x86_64-unknown-linux-gnu.AppImage` or `.deb` | `marco-VERSION-x86_64-unknown-linux-gnu.tar.gz` |
| Linux ARM64 | No desktop bundle | `marco-VERSION-aarch64-unknown-linux-gnu.tar.gz` |

On macOS, **About This Mac** shows an Apple chip (ARM64) or Intel processor (x64). On Windows, look at **Settings → System → About → System type**. On Linux, run `uname -m`: `x86_64` means x64, and `aarch64` means ARM64. Windows ARM64 binaries are not provided.

## Desktop installation

### macOS

Open the matching DMG and drag `marco.app` into Applications. Alternatively, extract the `.app.tar.gz` and move the app to Applications. Open it from Applications, then eject the DMG.

The app is ad-hoc signed, without Apple notarization. For a download you trust and have verified, right-click the app in Finder, choose **Open**, then confirm **Open**. If macOS still blocks it, remove its quarantine attribute and open it again:

```sh
xattr -dr com.apple.quarantine /Applications/marco.app
```

### Windows

Run the x64 `-setup.exe` installer. It is unsigned, so SmartScreen may show an unknown-publisher warning. Verify the download before choosing to run it.

### Linux

For an AppImage, save it somewhere permanent and enable execution:

```sh
chmod +x marco-desktop-*.AppImage
./marco-desktop-VERSION-x86_64-unknown-linux-gnu.AppImage
```

Your distribution may require FUSE compatibility libraries. On Debian or Ubuntu, install the `.deb` with dependencies through apt instead:

```sh
sudo apt install ./marco-desktop-VERSION-x86_64-unknown-linux-gnu.deb
```

## CLI installation

Each CLI archive contains the `marco` executable (`marco.exe` on Windows), README, and both license files. Extract your architecture's archive into a new folder.

On macOS or Linux, copy the binary onto your PATH:

```sh
tar -xzf marco-VERSION-YOUR-TARGET.tar.gz
mkdir -p "$HOME/.local/bin"
install -m 755 marco "$HOME/.local/bin/marco"
export PATH="$HOME/.local/bin:$PATH"
marco --help
```

Add the PATH export to your shell startup file to keep it for future terminals. On Windows, extract the ZIP into a permanent folder such as `%LOCALAPPDATA%\marco\bin`, add that folder to your user **Path** environment variable, and open a new terminal. Run `marco --help` to check installation.

```sh
marco index FOLDER -o graph.json
marco export FOLDER --format markdown
```

## Verify a download

Download `SHA256SUMS` from the same release into the folder containing your downloaded assets. On Linux:

```sh
sha256sum --check --ignore-missing SHA256SUMS
```

Every downloaded asset checked should report `OK`. On macOS, run `shasum -a 256 <downloaded-file>`; on Windows, run PowerShell `Get-FileHash <downloaded-file> -Algorithm SHA256`. Compare the result with that filename's line in `SHA256SUMS`. Do not run a file whose checksum differs.

Build-provenance attestations are also attached to the assets. With GitHub CLI installed, verify an asset with:

```sh
gh attestation verify <downloaded-file> --repo Ka1Thakkar/marco
```
