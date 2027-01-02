# Windows packages

Builds the installer and the portable zip:

    pwsh packaging/windows/build.ps1 -Iscc <path to Inno Setup 7's ISCC.exe>

They end up in `target/package/out`, with their checksums in `SHA256SUMS.txt`. The Firefox extension is next to that folder, as `oxihaul-firefox-<version>.zip`.

- `oxihaul.iss`: the installer. It works without admin rights, and also replaces the programs when Oxihaul updates itself.
- `licences.ps1`: collects the licences of all libraries in one page.
- `README.txt`: goes into the portable zip.

## Publishing a version

Work happens on `develop`. `main` only gets what has been tested, and only `main` is released.

1. On `develop`, raise `version` in `Cargo.toml`, run `cargo check`, and commit both changed files.
2. Once the automatic checks pass there, merge `develop` into `main`.
3. Push a tag on `main` with exactly that version, such as `0.2.0`. `.github/workflows/release.yml` tests, builds and drafts a release.
4. Read the draft and publish it. Only then does *Check for updates* find it.

## Publishing the Firefox extension

It has its own version, in `extension/manifest.json`, and only needs a new one when something in `extension` changed. Mozilla never takes the same version twice.

Upload `oxihaul-firefox-<version>.zip` on the extension's page in the [Developer Hub](https://addons.mozilla.org/developers/). Mozilla signs it, and Firefox updates it by itself. If the extension passes on another kind of data, say so in `data_collection_permissions` and in `PRIVACY.md` first.

## Names

Oxihaul makes the links to these files itself, from the tag. So the tag must have the form `1.2.3`, and the file names must stay as they are.
