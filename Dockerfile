# syntax=docker/dockerfile:1
# lean-home in a FROM scratch image: one static binary, the HA frontend, and zoneinfo.
#   docker build --build-arg HA_FRONTEND=<pin from compat/versions.env> -t lean-home .
#   docker run -v /path/to/ha-config:/config -p 8123:8123 lean-home
# The config dir must be one HA has onboarded (lean-home has no onboarding yet; see README).

# Static musl build: Alpine's Rust targets musl via rust-toolchain.toml.
FROM alpine:3.24.4 AS build
RUN apk add --no-cache musl-dev gcc rustup \
 && rustup-init -y --default-toolchain none --profile minimal
ENV PATH="/root/.cargo/bin:${PATH}"
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
RUN rustup toolchain install
COPY crates/lean-home/Cargo.toml crates/lean-home/Cargo.toml
# Pre-build dependencies in their own layer so code changes only recompile lean-home
# (GHA layer caching persists image layers, not BuildKit cache mounts).
RUN mkdir -p crates/lean-home/src \
 && printf '\n[lints.cargo]\nunused_dependencies = "allow"\n' >> crates/lean-home/Cargo.toml \
 && echo 'fn main() {}' > crates/lean-home/src/main.rs \
 && cargo build --release --locked \
 && rm -rf crates/lean-home/src target/release/build/lean-home target/release/lean-home*
COPY crates ./crates
RUN touch crates/lean-home/src/main.rs \
 && cargo build --release --locked --offline \
 && strip -o /lean-home target/release/lean-home \
 && rm -rf target

# The frontend from the pinned home-assistant-frontend wheel (pure data, no Python needed at run
# time). Dropped: source maps, the ES5 build, and duplicate uncompressed/.br copies in
# frontend_latest and static (keeping .gz for all languages, which works over both HTTP and HTTPS).
# HA's Python: newer frontend releases require 3.14, as HA 2026.11 does.
FROM python:3.15.2-alpine3.24 AS frontend
ARG HA_FRONTEND
ARG FRONTEND_LANGS=all
RUN test -n "$HA_FRONTEND" || { echo "build with --build-arg HA_FRONTEND=<compat/versions.env>"; exit 1; }
RUN apk add --no-cache pigz \
 && pip install --no-cache-dir --no-deps --root-user-action=ignore --disable-pip-version-check --target /fe "home-assistant-frontend==$HA_FRONTEND" \
 && cd /fe/hass_frontend \
 && rm -rf frontend_es5 \
 && find . -name '*.map' -delete -o -name '*.map.gz' -delete -o -name '*.map.br' -delete \
 && find frontend_latest static -name '*.br' -delete \
 && find frontend_latest static -type f ! -name '*.gz' -exec sh -c 'for f; do if [ -f "$f.gz" ]; then rm "$f"; fi; done' _ {} + \
 && if [ "$FRONTEND_LANGS" = "en" ]; then \
      find static/translations static/locale-data -type f ! -name 'en-*' ! -name 'en.*' -delete; \
    fi \
 && find frontend_latest static -name '*.gz' -size +4k -print0 | xargs -0 -P "$(nproc)" -I{} sh -c 'pigz -dc "$1" | pigz -11 -p 1 > "$1.tmp" && mv "$1.tmp" "$1"' _ {}

# The system zone database, as Python's zoneinfo reads it: lean-home loads only the configured
# zone, so the rest costs disk, not memory.
FROM alpine:3.24.4 AS zoneinfo
RUN apk add --no-cache tzdata \
 && rm -rf /usr/share/zoneinfo/posix /usr/share/zoneinfo/right /usr/share/zoneinfo/*.tab /usr/share/zoneinfo/tzdata.zi

FROM scratch
COPY --from=build /lean-home /lean-home
COPY --from=frontend /fe/hass_frontend /hass_frontend
COPY --from=zoneinfo /usr/share/zoneinfo /usr/share/zoneinfo
# Runs as root, like HA's own image, so it can write a config dir HA created (.storage, the
# editors' YAML files).
EXPOSE 8123
ENTRYPOINT ["/lean-home", "--config", "/config", "--frontend", "/hass_frontend"]
