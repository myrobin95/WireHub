#!/bin/sh
set -eu

sdk_directory=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
sample_directory="$sdk_directory/../target/plugin-sdk/linux-x64"
case "$(uname -sm)" in
    'Linux x86_64') ;;
    *) echo 'The example requires x86_64 Linux.' >&2; exit 1 ;;
esac

mkdir -p "$sample_directory"
cc -std=c11 -Wall -Wextra -Werror -O2 -shared -fPIC -fvisibility=hidden \
    "$sdk_directory/sample/counter.c" -o "$sample_directory/counter.so"
hash_output=$(sha256sum "$sample_directory/counter.so")
digest=${hash_output%% *}
cat > "$sample_directory/plugin.json" <<EOF
{
  "id": "sdk-counter",
  "name": "SDK Counter",
  "version": "0.0.0",
  "target": "x86_64-linux",
  "abi_major": 1,
  "abi_minor": 0,
  "library": "counter.so",
  "sha256": "$digest",
  "writable": true
}
EOF
printf '%s\n' "$sample_directory/plugin.json"
