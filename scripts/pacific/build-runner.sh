#!/usr/bin/env bash
# Build the Linux engine that Cloud machines run, in Docker, as
# target/package/pacific-<version>-linux-x86_64.tar.gz.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
IMAGE="pacific-linux-build:1"
if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
  # Ubuntu 22.04: its older glibc runs on every newer machine image.
  docker build --platform linux/amd64 -t "$IMAGE" - <<'DOCKERFILE'
FROM ubuntu:22.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update -qq && apt-get install -y -qq \
      build-essential curl git ca-certificates pkg-config cmake clang rsync python3 \
      libfontconfig1-dev libfreetype-dev libasound2-dev libssl-dev \
    && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH RUSTUP_TOOLCHAIN=stable
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
DOCKERFILE
fi
mkdir -p "$ROOT/target/package"
docker run --rm --platform linux/amd64 \
  -v "$ROOT:/src:ro" -v "$ROOT/target/package:/src/target/package" \
  -v pacific-linux-target:/target -v pacific-linux-registry:/opt/cargo/registry -v pacific-linux-git:/opt/cargo/git \
  -w /src "$IMAGE" bash -euo pipefail -c '
    export CARGO_TARGET_DIR=/target LUAU_CXXFLAGS=-DNDEBUG
    git -C / config --global --add safe.directory /src
    cargo build --release --locked -p pacific
    version="$(grep -m1 "^version" Cargo.toml | sed "s/.*\"\(.*\)\".*/\1/")"
    name="pacific-$version-linux-x86_64"
    stage="$(mktemp -d)/$name"
    mkdir -p "$stage/licenses/fonts"
    install -m 755 /target/release/pacific /target/release/pacific-engine "$stage/"
    install -m 644 LICENSE THIRD_PARTY_NOTICES.md dist/pacific.desktop dist/pacific.png "$stage/"
    cp assets/fonts/licenses/* "$stage/licenses/fonts/"
    "$stage/pacific" --version
    "$stage/pacific-engine" --version
    tar -czf "target/package/$name.tar.gz" -C "$(dirname "$stage")" "$name"
  '
ls -lh "$ROOT"/target/package/pacific-*-linux-x86_64.tar.gz
