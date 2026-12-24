# FridgeDoor Server

One program that finds the photos in your folders, stores what it learns about them, and answers every browser at home.

## Building

It needs Rust, Git, CMake 4.3 and Clang, and `rust-toolchain.toml` picks the Rust version.
Build it from this folder, where Cargo finds which parts of the libraries to compile:

```sh
cargo build --release
```

Then run it from the root of the repository, where it finds the built pages in `client/dist`.

## Options

| Option      | Default          | Meaning                             |
| :---------- | :--------------- | :---------------------------------- |
| `--model`   | none, required   | the model reading photos & phrases  |
| `--address` | `127.0.0.1:8545` | where to listen                     |
| `--name`    | none             | another name for the server, repeat |
| `--data`    | `~/.fridgedoor`  | where previews & indexes are kept   |
| `--client`  | `client/dist`    | the built pages                     |

## Addresses

| Address                 | Answer                       |
| :---------------------- | :--------------------------- |
| `/api/timeline`         | the newest photos            |
| `/api/search`           | photos matching a phrase     |
| `/api/similar/<key>`    | photos closest to one        |
| `/api/status`           | progress & damaged files     |
| `/media/<key>/grid`     | a small preview              |
| `/media/<key>/screen`   | a preview filling a screen   |
| `/media/<key>/original` | the photo's own file         |

- The timeline returns 200 photos at a time, and `?before=<captured>.<key>` continues after the last one.
- A search returns 100 photos for `?text=`, and `&from=` and `&to=` limit when they were taken.
- Similar photos are also 100, starting with the photo itself.
- Previews are 320 and 1600 pixels.
- Times are in seconds since 1970 by the camera's own clock.

Requests from other websites, and for names the server wasn't given, are refused.

## Checks

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```
