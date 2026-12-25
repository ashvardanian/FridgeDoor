# FridgeDoor

![FridgeDoor banner](https://github.com/ashvardanian/ashvardanian/blob/master/repositories/FridgeDoor.jpg?raw=true)

__FridgeDoor__ is a photo library for your home.
Point it at your family's photo folders, and everyone can browse and search them from any browser in the house: the TV, the desktop, or even a smart fridge.
Everyone's memories end up in one place, like pictures on a fridge door.

## Asking Questions

Type what you remember, such as "dogs in Vermont last winter".
Photos that look right appear at once, and then only those from the place and dates you named stay.
Each part of the question it understood is shown, and the place or the dates can be changed with a tap.

- Places are countries, regions and towns, looked up on your own server from the position in each photo.
- Distances work around towns, as in "within 50 km of Paris" or just "near Paris".
- Dates are days, weeks, months, seasons and years, as in "yesterday", "since 2022" or "between May and August 2023".
- Everything else is matched by looks, so "birthday cake" needs no tags or albums.

A small language model on your own computer splits the question, so it can be rambling or in another language.
It answers what to look for, where and between which dates, and the server looks up the place and filters the photos.
Without one, questions are matched by looks alone.

## Design Goals

- Your folders are only read: photos are never moved, renamed or uploaded.
- A photo is known by its contents, so it can move between folders and still be the same photo.
- One program does everything, with no cloud account and no separate database.
- Every page works with arrow keys, Enter and Escape, so a TV remote is enough.

## Project Layout

```text
FridgeDoor/
├── server/                the program that finds, stores and serves photos
│   ├── fridgedoor.rs      its commands and settings
│   ├── files.rs           finding photos and recognizing copies
│   ├── photo.rs           decoding photos and what cameras wrote in them
│   ├── indexer.rs         keeping up with changes in the folders
│   ├── library.rs         storing photos, and listing the timeline and the board
│   ├── search.rs          the model and the index
│   ├── question.rs        what a question looks for, and where
│   ├── reader.rs          asking the language model to split it
│   ├── places.rs          naming where photos were taken
│   ├── places.tsv         the towns and regions of the world
│   ├── routes.rs          answers to the browsers
│   ├── browsers.rs        testing the whole server as browsers do
│   ├── testing.rs         a model and photos made up for the tests
│   ├── testing.heic       a small photo turned the way iPhones do
│   ├── Cargo.toml         the libraries it uses
│   └── README.md          its options and addresses
├── client/                the pages every browser opens
│   ├── index.html
│   ├── style.css
│   ├── client.ts          opening the page an address asks for
│   ├── navigation.ts      addresses, going back, and moving around with arrow keys
│   ├── library.ts         every photo, day by day
│   ├── question.ts        what was understood, and correcting it
│   ├── photos.ts          previews, the photos found, and the page of one
│   ├── fridge.webp        the drawing in the header, and a smaller one for phones
│   └── poppins.woff2      the font of the headings, with its license
├── assets/                pictures that older pages still show
├── Dockerfile             building the server and the pages
└── compose.yaml           running them beside a language model
```

## Under the Hood

The server is written in Rust and the client in plain TypeScript, with no interface framework.
The server runs on a computer at home, and any modern browser can be its screen.
Six libraries share that one process:

- [UForm](https://github.com/unum-cloud/UForm), in C++, turns photos and phrases into comparable vectors.
- [USearch](https://github.com/unum-cloud/USearch), in C++, finds the closest photos, within dates if you ask.
- [UStore](https://github.com/unum-cloud/UStore), in C++, keeps previews and vectors, and finds photos by their JSON details.
- [UCall](https://github.com/unum-cloud/UCall), in C++, answers every screen, gathering their searches into batches.
- [StringZilla](https://github.com/ashvardanian/StringZilla), in C and C++, recognizes photos by hashing many files at once.
- [ForkUnion](https://github.com/ashvardanian/ForkUnion), in C++, decodes photos across the processor's cores.

## Quick Start

With [Docker](https://docs.docker.com/get-started/get-docker/), one command builds FridgeDoor and starts it beside its language model:

```sh
git clone https://github.com/ashvardanian/FridgeDoor
cd FridgeDoor
MODEL=~/model.safetensors PHOTOS=~/Pictures docker compose up
```

Then open `http://127.0.0.1:8545`.
The first start downloads about 3 GB, and the language model takes about 4.5 GB of memory.
To open it to the whole home, add `ADDRESS=0.0.0.0`.

## Building It

Without Docker, building needs [Rust](https://rustup.rs), [Node.js](https://nodejs.org), Git, CMake 4.3 and Clang 22, or Xcode 26 on a Mac.
UForm also names a few codec libraries, which on a Mac come from Homebrew: `brew install cmake jpeg-turbo libpng webp ffmpeg`.

```sh
git clone https://github.com/ashvardanian/FridgeDoor
cd FridgeDoor
(cd client && npm ci && npm run build)
(cd server && cargo build --release)
server/target/release/fridgedoor serve --model model.safetensors --client client/build_release ~/Pictures /Volumes/Camera
```

The model is a UForm checkpoint that reads both images and text, in the `.safetensors` format.
Open the address the server prints, and photos appear as they are indexed.

Other devices can only connect once the server listens beyond its own machine:

```sh
server/target/release/fridgedoor serve --model model.safetensors --client client/build_release \
    --address 0.0.0.0:8545 --name fridge.local ~/Pictures
```

To read questions with a language model, run one with [llama.cpp](https://github.com/ggml-org/llama.cpp) and name its address with `--reader`:

```sh
llama-server --hf-repo ggml-org/gemma-4-E2B-it-GGUF:Q4_0 --no-mmproj --ctx-size 4096 --port 8080
```

The [server's own page](server/README.md) lists every option and address.

If you plan to commit, let Git check the formatting and the message first:

```sh
git config core.hooksPath .githooks
```

## Current Limits

- There are no accounts, so everyone on the network it listens to can see every photo, and pin or unpin it.
- JPEG, PNG, WebP and HEIC photos are indexed, but not raw files, videos or the moving part of Live Photos.
- HDR photos are shown without their extra brightness.
- Folders are scanned every ten minutes, and a file is read again only when its size or modification time changes, or after a restart if it was damaged.
- Previews of deleted photos stay in the data folder, so a drive that is plugged in again needs no indexing.
- Dates that depend on your life, like "the summer before we moved", are matched by looks alone.
- People can't be found by name.
- Photos without a position can't be found by place, and villages of fewer than 1,000 people go by the closest town.

## Finding Copies

Any folders can be checked for photos stored more than once, whatever their names, with no model:

```sh
server/target/release/fridgedoor duplicates ~/Pictures /Volumes/Camera
```

## Credits

Names of places come from [GeoNames](https://www.geonames.org), under the [Creative Commons Attribution 4.0 license](https://creativecommons.org/licenses/by/4.0/), shortened to towns of 1,000 people and more.

The earlier Python demo, which searched public image datasets with Streamlit, remains in the Git history.
