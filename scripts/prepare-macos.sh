#!/bin/sh
# Print an isolated storage path for KEPLER_STORAGE_REPO. Existing checkouts are untouched.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
revision=$(tr -d '\r\n' < "$root/scripts/storage-revision")
source=${1:-"$root/../../TACFLOW/tac-db"}
destination="$root/target/storage-$revision"
if [ ! -d "$destination" ]; then
    mkdir -p "$root/target"
    git clone --quiet --no-checkout --no-hardlinks -- "$source" "$destination"
    git -C "$destination" checkout --quiet --detach "$revision"
fi
if [ "$(git -C "$destination" rev-parse HEAD)" != "$revision" ] ||
   [ -n "$(git -C "$destination" status --porcelain)" ]; then
    echo "The isolated storage checkout was changed. Inspect $destination before continuing." >&2
    exit 1
fi
printf '%s\n' "$destination"
