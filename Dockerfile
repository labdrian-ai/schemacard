# schemacard as a container: a static musl binary on a small Alpine image.
#
#   docker build -t schemacard .
#   docker run --rm -v schemacard:/data schemacard init
#   docker run --rm -v schemacard:/data -v "$PWD/examples:/examples:ro" \
#     schemacard source add shop --driver sqlite --dsn /examples/acme.db
#   docker run --rm -v schemacard:/data -v "$PWD/examples:/examples:ro" schemacard sync
#   docker run --rm -p 127.0.0.1:8080:8080 -v schemacard:/data -v "$PWD/examples:/examples:ro" \
#     -e SCHEMACARD_HTTP_TOKEN=change-me schemacard
#
# The store and the key live in the /data volume. Back the volume up: without
# the key, stored connection strings cannot be read.

FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev cmake make perl
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked \
 && strip target/release/schemacard \
 && ./target/release/schemacard --version

FROM alpine:3
LABEL org.opencontainers.image.title="schemacard" \
      org.opencontainers.image.description="Self-hosted knowledge service for your databases, served to AI agents over MCP" \
      org.opencontainers.image.source="https://github.com/labdrian-ai/schemacard" \
      org.opencontainers.image.licenses="MIT"
# ca-certificates: the trusted roots for sslrootcert=system.
RUN apk add --no-cache ca-certificates \
 && addgroup -S -g 10001 schemacard \
 && adduser -S -D -H -u 10001 -G schemacard -h /data schemacard \
 && mkdir -p /data \
 && chown schemacard:schemacard /data \
 && chmod 0700 /data
COPY --from=build /src/target/release/schemacard /usr/local/bin/schemacard
ENV HOME=/data \
    SCHEMACARD_DB=/data/schemacard.db \
    SCHEMACARD_KEY_FILE=/data/key
USER schemacard:schemacard
WORKDIR /data
VOLUME ["/data"]
EXPOSE 8080
ENTRYPOINT ["schemacard"]
# Serves HTTP on every interface of the container. It needs a token
# (SCHEMACARD_HTTP_TOKEN, or --token-file on a mounted secret) and accepts the
# Host headers localhost and 127.0.0.1; add --allowed-host for other names.
CMD ["serve", "--http", "0.0.0.0:8080", "--allowed-host", "localhost", "--allowed-host", "127.0.0.1"]
