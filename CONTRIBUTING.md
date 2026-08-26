# Contributing

## Checks

Run the same checks as CI before opening a PR:

```powershell
cargo fmt --check
cargo test
cargo clippy --all-targets --all-features -- -D warnings
cargo publish --dry-run
```

`deskpty` is Windows-only at runtime. CI also builds the unsupported-platform
stubs on Linux so packaging failures are caught early.

## Release automation

Releases are managed by release-plz plus a small Windows binary packaging
workflow.

The normal flow is:

1. Merge feature and fix PRs into `master`.
2. release-plz opens or updates a release PR.
3. Review the version bump and `CHANGELOG.md`.
4. Merge the release PR.
5. release-plz creates the `vX.Y.Z` tag, creates the GitHub Release, and
   publishes the crate to crates.io. `release_always = false` keeps publishing
   tied to merging the release PR instead of every commit on `master`.
6. The `Release binaries` workflow builds `deskpty.exe` and
   `deskpty-helper.exe`, zips them with `README.md` and `LICENSE`, and attaches
   the zip plus `SHA256SUMS.txt` to the GitHub Release.

### GitHub App setup

Create a GitHub App for release automation and install it on this repository.
Give it these repository permissions:

- Contents: read and write
- Pull requests: read and write
- Metadata: read
- Administration: read and write, only if tag protection rules require it

Store these repository variables:

- `APP_ID`: the GitHub App ID
- `APP_CLIENT_ID`: the GitHub App client ID, kept for reference and future API use

Store this repository secret:

- `APP_PRIVATE_KEY`: the private key for the GitHub App

The release-plz workflow uses `actions/create-github-app-token` to mint a
short-lived installation token. This matters because pull requests, tags, and
releases created with the default `GITHUB_TOKEN` do not trigger follow-up
GitHub Actions workflows. The App token lets the release PR run CI and lets the
published GitHub Release trigger the binary packaging workflow.

### crates.io setup

Before the first crates.io release:

1. Confirm `deskpty` is available on crates.io. Crate names are
   first-come-first-served and cannot be reused after another crate takes them.
2. Run the package checks:

   ```powershell
   cargo package --list
   cargo publish --dry-run
   ```

3. Log in to crates.io locally:

   ```powershell
   cargo login
   ```

4. Publish `0.1.0` manually:

```powershell
cargo publish
```

After the first manual publish, configure Trusted Publishing on crates.io for:

- Owner: `tarik02-org`
- Repository: `deskpty`
- Workflow: `release-plz.yml`
- Environment: none

The default workflow is set up for crates.io Trusted Publishing. The workflow
has `id-token: write`, and intentionally does not set `CARGO_REGISTRY_TOKEN`.
New crates cannot be published through Trusted Publishing for their first
version, so this repository needs the one manual publish above before
release-plz can publish future versions.

If trusted publishing is unavailable, create a crates.io API token, store it as
`CARGO_REGISTRY_TOKEN`, and add this environment variable to the release-plz
step:

```yaml
CARGO_REGISTRY_TOKEN: ${{ secrets.CARGO_REGISTRY_TOKEN }}
```

## Manual binary packaging

If GitHub Actions is unavailable, build and package from a clean checkout:

```powershell
cargo build --release
mkdir dist
Compress-Archive `
  -Path target\release\deskpty.exe,target\release\deskpty-helper.exe,README.md,LICENSE `
  -DestinationPath dist\deskpty-vX.Y.Z-x86_64-pc-windows-msvc.zip
```
