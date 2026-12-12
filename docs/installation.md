# Installation

[← Back to the README](../README.md)

## From crates.io

With a Rust toolchain (1.91 or newer) installed via
[rustup](https://rustup.rs):

```sh
cargo install kiekin
```

## Prebuilt binaries

Download the archive for your platform from the
[releases page](https://github.com/javaLux/kiekin/releases). Archives are
available for `macos-universal`, `linux-x86_64` and `linux-arm64`. For
example, version 0.1.0 on macOS, with checksum verification:

```sh
curl -LO https://github.com/javaLux/kiekin/releases/download/v0.1.0/kiekin-v0.1.0-macos-universal.tar.gz
curl -LO https://github.com/javaLux/kiekin/releases/download/v0.1.0/SHA256SUMS
shasum -a 256 -c SHA256SUMS --ignore-missing
tar xzf kiekin-v0.1.0-macos-universal.tar.gz
mv kiekin-v0.1.0-macos-universal/kiekin ~/.local/bin/   # or any directory in your PATH
```

The Linux binaries are statically linked (musl) and run on any distribution.

## macOS: “kiekin cannot be verified”

The macOS binary is not notarized by Apple yet. Downloaded with `curl` (as
above) it runs as is. A browser marks the download as quarantined, and
Gatekeeper blocks it. Remove the mark once:

```sh
xattr -dr com.apple.quarantine kiekin-v0.1.0-macos-universal
```

Or allow it under *System Settings → Privacy & Security → Open Anyway*.

## From source

```sh
cargo install --git https://github.com/javaLux/kiekin
```

Or clone and build it yourself:

```sh
git clone https://github.com/javaLux/kiekin.git
cd kiekin
cargo build --release   # the binary is target/release/kiekin
```
