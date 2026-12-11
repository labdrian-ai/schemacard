#!/bin/sh
# Starts a PostgreSQL server with TLS for the live TLS tests of the
# PostgreSQL driver, and prints the variables that turn the tests on.
#
#   scripts/pg-tls.sh DIR [PORT]
#
# DIR receives a throwaway test PKI made with openssl:
#   ca.crt        the CA the server certificate chains to
#   other-ca.crt  a CA the server does not use (for "untrusted CA" tests)
#   client.crt    a client certificate for the role certuser, signed by ca
#   client.key    its key, mode 0600
# The server certificate names only "localhost", so connecting to
# 127.0.0.1 is a host-name mismatch for verify-full. The certificates
# expire after 2 days: run the script again to make new ones.
#
# The server (container schemacard-pg-tls, PostgreSQL 17) listens on
# 127.0.0.1:PORT (default 5433). Over TCP it accepts only TLS: the user
# postgres with its password (postgres), and the role certuser with a client
# certificate. Remove it with: docker rm -f schemacard-pg-tls
set -eu

dir=${1:?usage: scripts/pg-tls.sh DIR [PORT]}
port=${2:-5433}
name=schemacard-pg-tls
image=postgres:17-alpine

mkdir -p "$dir"
dir=$(cd "$dir" && pwd)
cd "$dir"

# ca: a CA certificate with its key.
ca() {
    openssl req -x509 -newkey rsa:2048 -nodes -days 2 -sha256 \
        -keyout "$1.key" -out "$1.crt" -subj "/CN=$2" \
        -addext "basicConstraints=critical,CA:TRUE" \
        -addext "keyUsage=critical,keyCertSign,cRLSign" 2>/dev/null
}

# leaf NAME CN EXTENSIONS: a certificate signed by ca.
leaf() {
    openssl req -newkey rsa:2048 -nodes -keyout "$1.key" -out "$1.csr" \
        -subj "/CN=$2" 2>/dev/null
    printf '%s\n' "$3" > "$1.ext"
    openssl x509 -req -in "$1.csr" -CA ca.crt -CAkey ca.key -CAcreateserial \
        -days 2 -sha256 -extfile "$1.ext" -out "$1.crt" 2>/dev/null
    rm -f "$1.csr" "$1.ext"
}

ca ca "schemacard test CA"
ca other-ca "schemacard untrusted test CA"
leaf server localhost "subjectAltName=DNS:localhost
extendedKeyUsage=serverAuth
basicConstraints=CA:FALSE"
leaf client certuser "extendedKeyUsage=clientAuth
basicConstraints=CA:FALSE"
chmod 600 client.key server.key ca.key other-ca.key

# Over TCP only TLS is accepted, so a connection that succeeds was
# encrypted, and sslmode=disable must fail.
printf '%s\n' \
    'local all all trust' \
    'hostssl all certuser all cert' \
    'hostssl all all all scram-sha-256' > pg_hba.conf

docker rm -f "$name" >/dev/null 2>&1 || true
# The server needs its key owned by the postgres user, so the files are
# copied in before the image's entrypoint starts.
docker run -d --name "$name" -e POSTGRES_PASSWORD=postgres \
    -p "127.0.0.1:$port:5432" -v "$dir:/certs:ro" "$image" sh -c '
        set -e
        for f in server.crt server.key ca.crt pg_hba.conf; do
            cp "/certs/$f" "/var/lib/postgresql/$f"
        done
        chown postgres:postgres /var/lib/postgresql/server.key /var/lib/postgresql/pg_hba.conf
        chmod 600 /var/lib/postgresql/server.key
        exec docker-entrypoint.sh postgres \
            -c ssl=on \
            -c ssl_cert_file=/var/lib/postgresql/server.crt \
            -c ssl_key_file=/var/lib/postgresql/server.key \
            -c ssl_ca_file=/var/lib/postgresql/ca.crt \
            -c hba_file=/var/lib/postgresql/pg_hba.conf' >/dev/null

# The entrypoint runs a socket-only server for initdb, then the real one,
# which is the first to listen on TCP.
tries=0
until docker exec "$name" pg_isready -q -h 127.0.0.1 -U postgres 2>/dev/null; do
    tries=$((tries + 1))
    if [ "$tries" -gt 60 ]; then
        docker logs "$name" >&2
        echo "the TLS server did not start" >&2
        exit 1
    fi
    sleep 1
done
if [ "$(docker exec "$name" psql -U postgres -tAc 'SHOW ssl')" != on ]; then
    echo "pg-tls: SHOW ssl did not answer on (the server is not using TLS, or psql failed)" >&2
    docker logs "$name" >&2
    exit 1
fi
docker exec "$name" psql -U postgres -qc 'CREATE ROLE certuser LOGIN'

echo "SCHEMACARD_TEST_PG_TLS_DIR=$dir"
echo "SCHEMACARD_TEST_PG_TLS_PORT=$port"
