#!/bin/sh
# Smoke-tests a schemacard container image: it runs as uid 10001, has git for HTTPS, refuses to
# serve HTTP without a token, answers 401 without the bearer token, and stops
# cleanly on docker stop. The release workflow runs it on the exact build it
# pushes.
#
# usage: scripts/image-smoke.sh <image> [host port, default 18080]
set -eu

image=${1:?usage: image-smoke.sh <image> [port]}
port=${2:-18080}
name=schemacard-smoke-$$

fail() {
    echo "image-smoke: $*" >&2
    docker rm -f -v "$name" > /dev/null 2>&1 || true
    exit 1
}

docker run --rm "$image" --version

# Code repositories need git with its HTTPS helper, run as the image's user.
docker run --rm --entrypoint sh "$image" -c \
    'git --version && test -x "$(git --exec-path)/git-remote-https"' \
    || fail "git or its HTTPS helper is missing from the image"

uid=$(docker run --rm --entrypoint id "$image" -u)
[ "$uid" = 10001 ] || fail "runs as uid $uid, not 10001"

# The default command must refuse to start without a token. It runs detached
# and is waited for at most 30 seconds, so an image that serves anyway fails
# here instead of hanging the job.
docker run -d --name "$name" "$image" > /dev/null
rc=0
status=$(timeout 30 docker wait "$name") || rc=$?
if [ "$rc" = 124 ]; then
    fail "the default command was still running after 30 seconds with no token"
elif [ "$rc" != 0 ]; then
    fail "docker wait failed (exit $rc)"
fi
out=$(docker logs "$name" 2>&1)
# -v: the image declares a volume, and each run would leave one behind.
docker rm -v "$name" > /dev/null
[ "$status" != 0 ] || fail "the default command exited 0 with no token"
case "$out" in
    *"refusing to serve"*) ;;
    *) fail "the default command failed for another reason (exit $status): $out" ;;
esac

docker run -d --name "$name" -p "127.0.0.1:$port:8080" \
    -e SCHEMACARD_HTTP_TOKEN=smoke-token "$image" > /dev/null
code=000
for _ in 1 2 3 4 5 6 7 8 9 10; do
    code=$(curl -s --max-time 5 -o /dev/null -w '%{http_code}' -X POST "http://localhost:$port/mcp") || true
    [ "$code" != 000 ] && break
    sleep 1
done
[ "$code" = 401 ] || fail "POST /mcp without the bearer token answered $code, not 401"

# STOPSIGNAL SIGINT: the server exits by itself as stopped by SIGINT (130),
# after killing any git its tool calls started, not by SIGKILL (137).
docker stop -t 10 "$name" > /dev/null
exit_code=$(docker inspect -f '{{.State.ExitCode}}' "$name")
docker rm -v "$name" > /dev/null
[ "$exit_code" = 130 ] || fail "docker stop ended the server with exit code $exit_code, not 130"

echo "image-smoke: $image passed"
