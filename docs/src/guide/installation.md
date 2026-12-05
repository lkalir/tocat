# Installation

```console
$ cargo install --locked tocat
```

From a checkout, where the crate lives in `crates/tocat-cli` and is named for
the binary it produces:

```console
$ cargo install --path crates/tocat-cli
```

The workspace pins a stable toolchain in `rust-toolchain.toml`, and
`.cargo/config.toml` sets `--cfg tokio_unstable` for the whole build graph,
which `tokio-console` requires.

A Nix flake is provided. `nix develop` gives the toolchain, the cargo tooling,
`mdbook` and `tombi`, and a handful of things worth having next to a relay
(`socat`, `websocat`, `netcat`, `tcpdump`, `pv`, `hyperfine`, `tokio-console`).
`nix build` builds the binary.

## Release downloads

Each release of `tocat` on GitHub carries builds for x86_64 and aarch64 Linux,
in two variants:

| Variant        | Plugins                           | Binary size |
| -------------- | --------------------------------- | ----------- |
| `tocat`        | All of them                       | about 30 MB |
| `tocat-nowasm` | All but [`wasm`](plugins/wasm.md) | about 15 MB |

Leaving out `wasm` drops the WebAssembly runtime, which is half the binary.
Choose `tocat-nowasm` when you do not load guests. `tocat --list-plugins` shows
what an installed binary has.

Both variants are linked statically against musl, so the same download runs on
any Linux distribution of that architecture, glibc or musl, and depends on
nothing. Each comes as:

- **A `.deb`, `.rpm` or `.apk` package.** It installs `/usr/bin/tocat` and the
  config schema as `/usr/share/tocat/tocat.schema.json`.
- **A `.tar.gz` archive** such as
  `tocat-0.3.0-x86_64-unknown-linux-musl.tar.gz`. It holds one directory with
  the `tocat` binary, the schema, the README and both licences, and needs only
  `tar` and `gzip` to unpack.

The packages are unsigned, so the package manager has to be told to accept them:

```console
$ apt install ./tocat_0.3.0_amd64.deb
$ dnf install --nogpgcheck ./tocat-0.3.0-1.x86_64.rpm
$ apk add --allow-untrusted ./tocat_0.3.0_x86_64.apk
```

The two variants install the same files, so they cannot both be installed.
Installing one with `apt` or `dnf` (with `--allowerasing`) removes the other.
`apk` wants the installed one removed first, with `apk del tocat` or
`apk del tocat-nowasm`. `tocat-nowasm` satisfies anything that depends on
`tocat`.

`SHA256SUMS` lists the checksum of every download, and each download also has
its own `.sha256` beside it. Check a download against either before installing:

```console
$ sha256sum -c --ignore-missing SHA256SUMS
tocat_0.3.0_amd64.deb: OK
$ sha256sum -c tocat_0.3.0_amd64.deb.sha256
tocat_0.3.0_amd64.deb: OK
```

### Building them yourself

`just package` builds every package and archive above for the architecture of
the machine it runs on, into `target/packages`, with the same checksum files. It
needs the dev shell, which provides `nfpm` and the musl C compiler that the
static build links with.

```console
$ nix develop --command just package
# Only some formats: deb, rpm, apk, tar
$ FORMATS="deb tar" nix develop --command just package
```

The maintainer field comes from `git config` unless `MAINTAINER` is set.

## Choosing plugins

Plugins are cargo features of the `tocat` crate. The default feature
`all-plugins` turns on everything, and features are additive, so subtracting one
means turning the defaults off and naming what you want back.

```console
$ cargo install --locked tocat
# Only tee
$ cargo install --locked tocat --no-default-features --features tee
# tee and rate
$ cargo install --locked tocat --no-default-features --features tee,rate
# Everything except WASM, which is most of the build time
$ cargo install --locked tocat --no-default-features --features all-plugins-no-wasm
# No plugins at all
$ cargo install --locked tocat --no-default-features
```

| Feature               | Gives                                                                         |
| --------------------- | ----------------------------------------------------------------------------- |
| `all-plugins`         | Every plugin below. On by default                                             |
| `all-plugins-no-wasm` | Every plugin except `wasm`, which is what wasmtime costs to build             |
| `block`               | [`block`](plugins/block.md)                                                   |
| `compress`            | [`compress` and `decompress`](plugins/compress.md), and a zstd dependency     |
| `hash`                | [`hash`](plugins/hash.md), and the RustCrypto digest crates                   |
| `limit`               | [`limit`](plugins/limit.md)                                                   |
| `process`             | [`process`](plugins/process.md)                                               |
| `rate`                | [`rate`](plugins/rate.md)                                                     |
| `tee`                 | [`tee`](plugins/tee.md)                                                       |
| `throttle`            | [`throttle`](plugins/throttle.md)                                             |
| `timeout`             | [`timeout`](plugins/timeout.md)                                               |
| `wasm`                | [`wasm`](plugins/wasm.md), and a wasmtime dependency                          |
| `tokio-console`       | A `console-subscriber` layer, for inspecting the runtime with `tokio-console` |

Every plugin is a module of `tocat-plugins`, and a feature there enables both
the module and whatever optional dependencies it needs, so a build without
`compress` never compiles zstd and one without `wasm` never compiles wasmtime.
The `tocat` crate forwards its own features to that one and never names a
plugin.

A binary knows what it was built with, so `tocat --list-plugins` is the
authoritative answer for any given install: it prints each plugin and its one
line description. Naming a plugin the binary does not have is an error at
startup, with a suggestion drawn from the ones it does have.

## Building a guest

The [`wasm`](plugins/wasm.md) plugin loads modules rather than building them, so
nothing above produces one. `sdk/wasm/` is a CMake package that installs the
guest ABI header and a `tocat_add_wasm_guest()` function, and builds the example
guests with it. Installing it needs no compiler; building a guest needs a clang,
any clang, since a guest imports nothing and has no WASI to link against.

```console
$ cmake -S sdk/wasm -B build/wasm \
        -DCMAKE_TOOLCHAIN_FILE=$PWD/sdk/wasm/cmake/wasm32-toolchain.cmake
$ cmake --build build/wasm
```

## Building this book

The documentation is an [mdbook](https://rust-lang.github.io/mdBook/) in
`docs/`. `mdbook` is in the dev shell; otherwise `cargo install mdbook`.

```console
$ mdbook serve docs --open
$ mdbook build docs
```
