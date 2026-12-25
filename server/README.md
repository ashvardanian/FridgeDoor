# FridgeDoor Server

One program that finds the photos in your folders, stores what it learns about them, and answers every browser at home.

## Building

It needs Rust, Git, CMake 4.3 and Clang 22 or Xcode 26, and `rust-toolchain.toml` picks the Rust version.
Build it from this folder, where Cargo finds which parts of the libraries to compile:

```sh
cargo build --release
```

Then run it from the root of the repository, and name the folder with the built pages:

```sh
server/target/release/fridgedoor serve --model <file> --client client/build_release <folder>...
```

## Options

| Option      | Default          | Meaning                              |
| :---------- | :--------------- | :----------------------------------- |
| `--model`   | none, required   | the model reading photos & phrases   |
| `--client`  | none, required   | the built pages                      |
| `--reader`  | none             | the language model reading questions |
| `--address` | `127.0.0.1:8545` | where to listen                      |
| `--name`    | none             | another name for the server, repeat  |
| `--data`    | `~/.fridgedoor`  | where previews & indexes are kept    |

## Addresses

| Address                 | Answer                      |
| :---------------------- | :-------------------------- |
| `/api/timeline`         | the newest photos           |
| `/api/search`           | photos matching a phrase    |
| `/api/question`         | a question split into parts |
| `/api/similar/<key>`    | photos closest to one       |
| `/api/photos/<key>`     | what is known about a photo |
| `/api/board`            | the pinned photos           |
| `/api/board/<key>`      | pins or unpins a photo      |
| `/api/board/surprise`   | random photos               |
| `/api/status`           | progress & damaged files    |
| `/media/<key>/grid`     | a small preview             |
| `/media/<key>/screen`   | a preview filling a screen  |
| `/media/<key>/original` | the photo's own file        |

- The timeline returns 200 photos at a time, and `?before=<captured>.<key>` continues after the last one.
- A search returns 100 photos for `?text=`, and `&place=`, `&from=` and `&to=` limit where and when they were taken.
  With `&within=`, photos at most that many kilometers from a town count too.
  Without a text it returns the newest ones.
- A question takes `?text=` and `&now=`, the time by the asker's clock, and answers the text, place, distance and dates to search for.
  It is up to 300 bytes long, and takes up to 30 seconds with a slow model.
  Places are full names, such as `Vermont, United States`.
- Similar photos are also 100, starting with the photo itself.
- The board is in the order photos were pinned, `PUT` pins one, `DELETE` unpins it, and both return the new board.
- A surprise is up to 64 photos of the library.
- Previews are JPEG files of up to 320 and 1600 pixels, for every format of a photo.
- An original is sent as it is, and few browsers can show HEIC.
- Times are in seconds since 1970 by the camera's own clock.

The reader is any server with the `/v1/chat/completions` address that can keep its answers to a JSON schema, such as the one of llama.cpp.
It gets nothing but the question and the date, and when it fails, the question is matched by looks alone.

Requests from other websites, and for names the server wasn't given, are refused.

## Checks

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```
