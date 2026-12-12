# Contributing to kiekin

Feedback, suggestions and bug reports are welcome. Your input helps make
kiekin better.

## How to contribute

1. **Fork** this repository and **create a branch** for your changes.
2. Make your changes, keeping them clean and well-documented.
3. **Check** them with `cargo fmt`, `cargo clippy --all-targets -- -D warnings`
   and `cargo test`, as the CI does.
4. **Commit** with a meaningful message and **push** the branch to your fork.
5. Open a pull request from your branch to the main repository.

## Development

```sh
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt
```

CI runs formatting, clippy and the tests on Linux and macOS for every push
to `main` and every pull request. Pushing a tag `vX.Y.Z` that matches the
version in `Cargo.toml` builds the release archives.

## Found a bug?

Report issues or suggestions via
[GitHub Issues](https://github.com/javaLux/kiekin/issues).
