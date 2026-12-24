# FridgeDoor

FridgeDoor is becoming the media library of your home: photos stay in your own folders, and every browser on the home network, the TV included, can search and browse them.
The server is written in Rust, the client in TypeScript, and nothing is uploaded anywhere.

> 🚧 The server does not serve the client yet.
> Today the Rust program finds identical photos across your folders, and the client builds on its own.

## Finding Copies

Point it at any folders, and it lists the photos stored more than once, whatever their names:

```sh
git clone https://github.com/ashvardanian/FridgeDoor
cd FridgeDoor
cargo run --release -- ~/Pictures /Volumes/Camera
```

Your files are only read, never moved, changed or deleted.
It reads and hashes sixteen files at a time with the multi-stream SHA-256 of [StringZilla](https://github.com/ashvardanian/StringZilla), and compares photos by the first half of that hash.
Folders and files it can't read are named and skipped.

It needs [Rust](https://rustup.rs), CMake and a C compiler.

## Searching Photos

The home server will combine four engines in one process, with no separate database to run:

- [UForm](https://github.com/unum-cloud/UForm) turns photos and phrases into comparable vectors, so "grandma's birthday cake" needs no tags.
- [USearch](https://github.com/unum-cloud/USearch) finds the closest photos, by meaning and by place.
- [UStore](https://github.com/unum-cloud/UStore) keeps previews, dates and pins together, in transactions.
- [UCall](https://github.com/unum-cloud/UCall) serves every screen in the house, answering their searches in batches.

## TV Browsing

The client is plain TypeScript with no interface framework, and it works with only the arrow keys, Enter and Escape, so a TV remote will be enough.
Build it with [Node.js](https://nodejs.org):

```sh
cd client
npm ci
npm run build
```

## Repository Layout

```text
fridgedoor.rs   the program
library.rs      finding photos and naming them by their contents
client/         the pages every browser opens
```

The earlier Python demo, which searched public image datasets with Streamlit, remains in the Git history.
