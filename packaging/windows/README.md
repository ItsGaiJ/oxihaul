# Windows packages

Builds the installer, the portable zip and the Firefox extension's file:

    pwsh packaging/windows/build.ps1 -Iscc <path to Inno Setup 7's ISCC.exe>

They end up in `target/package/out`, with their checksums in `SHA256SUMS.txt`.

- `oxihaul.iss`: the installer. It works without admin rights, and also replaces the programs when Oxihaul updates itself.
- `licences.ps1`: collects the licences of all libraries in one page.
- `README.txt`: goes into the portable zip.

## Publishing a version

Work happens on `develop`. `main` only gets what has been tested, and only `main` is released.

1. On `develop`, raise `version` in `Cargo.toml`, run `cargo check`, and commit both changed files.
2. Once the automatic checks pass there, merge `develop` into `main`.
3. Push a tag on `main` with exactly that version, such as `0.2.0`. `.github/workflows/release.yml` tests, builds and drafts a release.
4. Read the draft and publish it. Only then does *Check for updates* find it.

Oxihaul makes the links to these files itself, from the tag. So the tag must have the form `1.2.3`, and the file names must stay as they are.
