#!/bin/sh
# Drop root before starting the API. Volumes written by earlier images (which
# ran as root) are handed to the unprivileged `app` user once; when the
# container is already started as a non-root user, run as that user unchanged.
set -e

if [ "$(id -u)" = "0" ]; then
  for dir in "${DATA_DIR:-/app/data}" "${CACHE_DIR:-/app/cache}"; do
    mkdir -p "$dir"
    if [ "$(stat -c %u "$dir")" != "10001" ] || [ -n "$(find "$dir" ! -user 10001 -print -quit)" ]; then
      chown -R app:app "$dir"
    fi
  done
  exec setpriv --reuid=app --regid=app --init-groups -- "$@"
fi

exec "$@"
