FROM node:24-slim AS client
WORKDIR /client
COPY client/package.json client/package-lock.json ./
RUN npm ci
COPY client/ ./
RUN npm run build

FROM ubuntu:26.04 AS server
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates clang-22 curl git libavcodec-dev libavformat-dev libavutil-dev libpng-dev \
    libswresample-dev libswscale-dev libturbojpeg0-dev libwebp-dev make ninja-build pipx
RUN PIPX_BIN_DIR=/usr/local/bin pipx install cmake==4.3.*
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
RUN ln -s clang-22 /usr/bin/cc
ENV PATH=/root/.cargo/bin:$PATH CC=clang-22 CXX=clang++-22
WORKDIR /server
COPY server/ ./
RUN cargo build --release --locked

FROM ubuntu:26.04
RUN apt-get update && apt-get install -y --no-install-recommends \
    libavcodec62 libavformat62 libavutil60 libpng16-16t64 libswresample6 libswscale9 libturbojpeg0 libwebp7 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=client /client/build_release /client
COPY --from=server /server/target/release/fridgedoor /usr/local/bin/
EXPOSE 8545
ENTRYPOINT ["fridgedoor"]
