# syntax=docker/dockerfile:1.7
# Stage 1: build
FROM rust:1.99.1-bookworm AS builder

WORKDIR /usr/src/botgek

# The LLD linker shortens Rust link times. No apt cache mount: the image's `docker-clean` setting and
# `rm -rf lists` emptied it every time; the layer cache is enough.
RUN apt-get update && apt-get install -y --no-install-recommends clang lld perl make && rm -rf /var/lib/apt/lists/*
ENV RUSTFLAGS="-C link-arg=-fuse-ld=lld"

# Step 1: cache the dependencies
COPY Cargo.toml Cargo.lock ./
# `build.rs` + `build-support/` produce the build-time version (there is no git in the context); without
# both the build script does not run and the version stays `+local`.
COPY build.rs build.rs
COPY build-support ./build-support
RUN mkdir -p src && echo "fn main() {}" > src/main.rs
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,target=/usr/src/botgek/target,sharing=locked \
    cargo build --locked --release

# Step 2: copy the real source and build the binary (reuses the target cache)
COPY src ./src
COPY build.rs build.rs
COPY build-support ./build-support

# The version details are embedded in the binary (no `.git` in the Docker context). Pass the tag by hand
# in a source build, otherwise the `Cargo.toml` version + `+local` is reported:
#   docker build --build-arg BOTGEK_VERSION=v0.2.0 --build-arg BOTGEK_SHA=$(git rev-parse --short HEAD) .
ARG BOTGEK_VERSION=""
ARG BOTGEK_SHA=""
ENV BOTGEK_BUILD_VERSION=$BOTGEK_VERSION \
    BOTGEK_GIT_SHA=$BOTGEK_SHA

RUN touch src/main.rs
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,target=/usr/src/botgek/target,sharing=locked \
    cargo build --locked --release && \
    cp target/release/botgek /usr/local/bin/botgek

# Stage 2: minimal runtime
FROM debian:bookworm-slim

# CA certificates for HTTPS and timezone data. No ffmpeg: Reddit merging is Rust, card GIFs come from a
# remote CDN, /gif-yap uses OpenH264 + libwebp (embedded in the binary).
RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates tzdata && \
    rm -rf /var/lib/apt/lists/*

RUN groupadd -g 1000 botgek && \
    useradd -u 1000 -g botgek -m -s /bin/sh botgek && \
    mkdir -p /app /app/data && chown -R botgek:botgek /app

USER botgek
WORKDIR /app

# The settings use the same persistent target as the database even if no volume is mounted on the data
# directory. Compose sets this value explicitly too.
ENV BOTGEK_SETTINGS_PATH=/app/data/settings.json

# Copy the binary
COPY --chmod=755 --from=builder --chown=botgek:botgek /usr/local/bin/botgek /app/botgek

# Polls `/api/ready` (Discord + SQLite) if the WebUI is on; otherwise always healthy.
# `restart: unless-stopped` does not restart an unhealthy container; `docker ps` shows the state.
HEALTHCHECK --interval=60s --timeout=10s --start-period=90s --retries=3 \
    CMD ["/app/botgek", "--healthcheck"]

# Run the bot
CMD ["/app/botgek"]
