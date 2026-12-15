# schemacard as a container: a static musl binary on a small Alpine image.
#
#   docker build -t schemacard .
#   docker run --rm -v schemacard:/data schemacard init
#   docker run --rm -v schemacard:/data -v "$PWD/examples:/examples:ro" \
#     schemacard source add shop --driver sqlite --dsn /examples/acme.db
#   docker run --rm -v schemacard:/data -v "$PWD/examples:/examples:ro" schemacard sync
#   docker run --rm -p 127.0.0.1:8080:8080 -v schemacard:/data -v "$PWD/examples:/examples:ro" \
#     -e SCHEMACARD_HTTP_TOKEN schemacard        # the token from your environment
#
# The store and the key live in the /data volume. Back the volume up: without
# the key, stored connection strings cannot be read. A bind mount instead of a
# named volume must be writable by uid 10001.

FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev cmake make perl
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY templates ./templates
RUN cargo build --release --locked \
 && strip target/release/schemacard \
 && ./target/release/schemacard --version

FROM alpine:3
LABEL org.opencontainers.image.title="schemacard" \
      org.opencontainers.image.description="Self-hosted knowledge service for your databases, served to AI agents over MCP" \
      org.opencontainers.image.source="https://github.com/labdrian-ai/schemacard" \
      org.opencontainers.image.licenses="MIT"
# ca-certificates: the trusted roots for sslrootcert=system and for git over
# HTTPS. git: cloning code repositories.
RUN apk add --no-cache ca-certificates git \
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
# The server stops on SIGINT or SIGTERM, killing any git its tool calls
# started; SIGINT is kept as the stop signal for images built before.
STOPSIGNAL SIGINT
ENTRYPOINT ["schemacard"]
# Serves HTTP on every interface of the container. It refuses to start without
# a token (SCHEMACARD_HTTP_TOKEN, or --token-file on a mounted secret) and
# accepts the same Host headers as the binary's default. Arguments after the
# image name replace this whole command, so to accept another name pass it all:
#   serve --http 0.0.0.0:8080 --allowed-host catalog.internal
CMD ["serve", "--http", "0.0.0.0:8080", "--allowed-host", "localhost", "--allowed-host", "127.0.0.1", "--allowed-host", "::1"]
