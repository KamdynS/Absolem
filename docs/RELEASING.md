# Releasing absolem

Three moving parts: a tag, the [dist](https://axodotdev.github.io/cargo-dist)
workflow that tag triggers, and — separately, by hand — crates.io.

## Before the tag

On `main`, with `Cargo.toml` carrying the version you mean to ship:

- `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`,
  and `cargo test` are green. CI runs all three on Linux and macOS.
- The CHANGELOG has an entry for the version; dist builds the release body
  out of it.
- `cargo publish --dry-run --locked` succeeds. `cargo package --list` shows
  no screenshot — `docs/assets/` is in the manifest's `exclude`.

## Tag

```sh
git tag -a v0.2.0 -m "v0.2.0"
git push origin v0.2.0
```

The tag is `v<version>`, matching `Cargo.toml`, on a commit that is on
`main`. The planning job rejects anything else before a runner builds
something.

## What the tag builds

`.github/workflows/v-release.yml` is generated: the configuration lives in
`dist-workspace.toml` and dist is pinned there at `0.34.0`. Edit the config,
not the YAML, then `dist generate`. Pushing the tag builds four targets:

| target | for |
|---|---|
| `aarch64-apple-darwin` | macOS, Apple silicon |
| `x86_64-apple-darwin` | macOS, Intel |
| `aarch64-unknown-linux-gnu` | Linux, arm64 |
| `x86_64-unknown-linux-gnu` | Linux, x86_64 |

Each archive goes onto the GitHub Release with a checksum, next to the source
tarball and `absolem-installer.sh`. That script picks the archive for the
host and installs into `$CARGO_HOME/bin`:

```sh
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/KamdynS/Absolem/releases/latest/download/absolem-installer.sh | sh
```

On a pull request the workflow runs `dist plan` only, so a broken config
fails in review rather than on the tag.

## crates.io

A `v*` tag does not publish the crate — that is
`.github/workflows/publish-crate.yml`, dispatched by hand after the release
exists:

```sh
gh workflow run publish-crate.yml -f dry_run=false
```

It needs a `CARGO_REGISTRY_TOKEN` repository secret: a crates.io API token
scoped to `absolem`. Without the secret, dispatch it with `dry_run` left at
its default `true` to package and verify the crate without uploading, or run
`cargo publish --locked` locally from the tag.

Publish after the GitHub Release, not before: until the crate is up,
`cargo install absolem` fails, and the README's binary install line is the
one that works.
