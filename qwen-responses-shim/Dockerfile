# Built on the GPU box by `docker compose up --build`, so it targets that host's
# architecture rather than whatever machine authored the file.
FROM rust:1.97-slim-bookworm AS build
WORKDIR /src
RUN apt-get update \
 && apt-get install -y --no-install-recommends pkg-config \
 && rm -rf /var/lib/apt/lists/*

# Resolve dependencies against a stub main so edits to src/ reuse this layer.
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src \
 && printf 'fn main() {}\n' > src/main.rs \
 && printf '\n' > src/lib.rs \
 && cargo build --release --locked --bin qwen-responses-shim \
 && rm -rf src

COPY src ./src
# Cargo skips a rebuild when only mtime changed, so force the real sources in.
RUN touch src/main.rs src/lib.rs \
 && cargo build --release --locked --bin qwen-responses-shim

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --no-create-home shim
COPY --from=build /src/target/release/qwen-responses-shim /usr/local/bin/
USER shim
EXPOSE 8787
ENTRYPOINT ["/usr/local/bin/qwen-responses-shim"]
