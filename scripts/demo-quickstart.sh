#!/bin/sh
# Plays the README quickstart on examples/acme.db, printing each command
# before it runs. Used to record docs/quickstart.cast:
#
#   asciinema rec --overwrite --headless --window-size 100x32 \
#     -c 'sh scripts/demo-quickstart.sh' docs/quickstart.cast
#   agg --font-size 14 docs/quickstart.cast docs/quickstart.gif
#
# It uses a throwaway store and key, never your own.
set -eu

bin=${SCHEMACARD_BIN:-schemacard}
demo=$(mktemp -d)
trap 'rm -rf "$demo"' EXIT
export SCHEMACARD_DB="$demo/schemacard.db"
export SCHEMACARD_KEY_FILE="$demo/key"

# Prints the arguments as a shell would need them typed: an argument with
# anything but plain word characters is single-quoted (none holds a quote).
shown() {
    line=""
    for arg in "$@"; do
        case "$arg" in
            *[!A-Za-z0-9_.:/=-]*) arg="'$arg'" ;;
        esac
        line="$line $arg"
    done
    printf '%s' "$line"
}

run() {
    printf '\033[1;32m$\033[0m schemacard%s\n' "$(shown "$@")"
    sleep 0.6
    "$bin" "$@"
    echo
    sleep 1.2
}

run init
# shellcheck disable=SC3046 # "source" is a schemacard subcommand here
run source add shop --driver sqlite --dsn examples/acme.db
run sync
run search customer
run describe shop:main.orders
run join shop:main.customers shop:main.products
run annotate shop:main.orders "One row per checkout; status moves pending -> paid -> shipped"
run glossary add "Basket size" "Average items per order" --link shop:main.order_items
run describe shop:main.orders
printf '\033[1;32m$\033[0m claude mcp add schemacard -- schemacard serve --stdio\n'
sleep 2
