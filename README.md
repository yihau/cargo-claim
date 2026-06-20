# cargo-claim

[![crates.io](https://img.shields.io/crates/v/cargo-claim.svg)](https://crates.io/crates/cargo-claim)

Reserve a crate name on crates.io by publishing an empty `0.0.0` placeholder.

## Install

```sh
cargo install cargo-claim
```

## Usage

The token is never passed on the command line. It is resolved like cargo does:
the `CARGO_REGISTRY_TOKEN` environment variable takes precedence, otherwise the
token saved by `cargo login` in `$CARGO_HOME/credentials.toml` is used.

```sh
# either log in once...
cargo login

# ...or pass the token via the environment
export CARGO_REGISTRY_TOKEN=cio...

# as a cargo subcommand
cargo claim my-crate-name

# or invoked directly
cargo-claim my-crate-name

# use the current directory's name as the crate name
cargo claim --here

# skip the confirmation prompt
cargo claim my-crate-name --yes

# see what would be sent without uploading
cargo claim my-crate-name --dry-run
```

It uploads a minimal `0.0.0` release (an empty `lib.rs` plus a manifest) straight
to the crates.io publish API to reserve the name.
