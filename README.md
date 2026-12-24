# FridgeDoor

![FridgeDoor banner](https://github.com/ashvardanian/ashvardanian/blob/master/repositories/FridgeDoor.jpg?raw=true)

Every home once had a hearth, the place where everyone ended up and the stories were told.
Later it was the fridge door, with its postcards, crooked magnets and one blurry photo nobody would take down.
Then our memories moved into phones and folders, and the door went bare.

__FridgeDoor__ is a hearth for the memories you share.
Throw everyone's photos in together, and they come back on whatever screen is near: the TV, the desktop, even the smart fridge itself.
Ask for "grandma's birthday cake", and there she is, blowing out the candles.

> 🚧 This is a prerelease.
> It has only been tried with small untrained models, so how well searches match is not measured yet.

## Design Goals

A family archive should outlive the software that shows it.
So FridgeDoor only reads your folders, and never moves, renames or uploads a photo.
A photo is known by its contents rather than its name, so it can move between folders and still be the same memory.

It should also be easy to live with.
One program does everything, with no cloud account and no separate database to look after.
The pages need only arrow keys, Enter and Escape, because the best screen in the house usually comes with a remote.

## Project Layout

```text
fridgedoor.rs   the program and its settings
library.rs      finding, decoding and storing photos
search.rs       the model and the index
routes.rs       answers to the browsers
testing.rs      a model and photos made up for the tests
client/         the pages every browser opens
.cargo/         which parts of the engines to compile
```

## Under the Hood

The server is written in Rust and the client in plain TypeScript, with no interface framework.
The server runs on a computer at home, and any modern browser can be its screen.
Six libraries share that one process:

- [UForm](https://github.com/unum-cloud/UForm), in C++, turns photos and phrases into comparable vectors.
- [USearch](https://github.com/unum-cloud/USearch), in C++, finds the closest photos, within dates if you ask.
- [UStore](https://github.com/unum-cloud/UStore), in C++, keeps previews, dates and vectors in step, in transactions.
- [UCall](https://github.com/unum-cloud/UCall), in C++, answers every screen, gathering their searches into batches.
- [StringZilla](https://github.com/ashvardanian/StringZilla), in C and C++, recognizes photos by hashing many files at once.
- [ForkUnion](https://github.com/ashvardanian/ForkUnion), in C++, decodes photos across the processor's cores.

## Quick Start

Building needs [Rust](https://rustup.rs), [Node.js](https://nodejs.org), Git, CMake 4.3 and Clang.
UForm also names a few codec libraries, which on a Mac come from Homebrew: `brew install cmake jpeg-turbo libpng webp ffmpeg`.

```sh
git clone https://github.com/ashvardanian/FridgeDoor
cd FridgeDoor
(cd client && npm ci && npm run build)
cargo run --release -- serve --model model.safetensors ~/Pictures /Volumes/Camera
```

The model is a UForm checkpoint that reads both images and text, in the `.safetensors` format.
Open the address the server prints, and photos appear as they are indexed.

Other devices can only connect once the server listens beyond its own machine:

```sh
cargo run --release -- serve --model model.safetensors --address 0.0.0.0:8545 --name fridge.local ~/Pictures
```

| Option      | Default          | Meaning                                                |
| :---------- | :--------------- | :----------------------------------------------------- |
| `--model`   | none, required   | the model that reads photos and phrases                |
| `--address` | `127.0.0.1:8545` | where to listen                                        |
| `--name`    | none             | a name browsers may use beside the IP address; repeats |
| `--data`    | `~/.fridgedoor`  | where previews, details and indexes are kept           |
| `--client`  | `client/dist`    | the built pages                                        |

## Current Limits

- There are no accounts, so everyone on the network it listens to can see every photo.
- JPEG, PNG and WebP photos are indexed, and HEIC ones, the usual format of an iPhone, are only listed as damaged by `/api/status`.
- Folders are scanned every ten minutes, and a file is read again only when its size or modification time changes.
- Previews of deleted photos stay in the data folder, so a drive that is plugged in again needs no indexing.
- Searching within dates works through the address below, and the pages have no control for it.

## Finding Copies

Any folders can be checked for photos stored more than once, whatever their names, with no model:

```sh
cargo run --release -- duplicates ~/Pictures /Volumes/Camera
```

## Server Addresses

The server answers at these addresses, and refuses requests from other websites and for names it wasn't given:

| Address                                    | Answer                                                             |
| :----------------------------------------- | :----------------------------------------------------------------- |
| `/api/timeline`                            | the 200 newest photos, or those `?before=` a `<captured>.<key>`    |
| `/api/search?text=`                        | the 100 closest photos, optionally taken `&from=` and `&to=` times |
| `/api/similar/<key>`                       | the 100 photos closest to one, itself first                        |
| `/api/status`                              | how many photos are shown and waiting, and which files are damaged |
| `/media/<key>/grid`, `/media/<key>/screen` | previews of 320 and 1600 pixels                                    |
| `/media/<key>/original`                    | the photo's own file                                               |

Times are in seconds since 1970 by the camera's own clock.

The earlier Python demo, which searched public image datasets with Streamlit, remains in the Git history.
