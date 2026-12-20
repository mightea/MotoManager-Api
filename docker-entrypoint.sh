#!/bin/sh
# Drop root before starting the API.
#
# Volumes written by earlier images (which ran as root) are handed to the
# unprivileged `app` user: the data dir, the cache dir and the directory that
# holds the SQLite file (DATABASE_URL may point outside DATA_DIR). If that
# cannot be done — e.g. a host dataset whose ACL mode refuses chown — the API
# keeps running as root, as before, with a warning, rather than failing to
# open its database. A container started as a non-root user runs unchanged.
set -e

APP_UID=10001

if [ "$(id -u)" != "0" ]; then
  exec "$@"
fi

db_dir=""
case "${DATABASE_URL:-}" in
  sqlite:*memory*) ;;
  sqlite://*) db_path="${DATABASE_URL#sqlite://}" ;;
  sqlite:*) db_path="${DATABASE_URL#sqlite:}" ;;
esac
if [ -n "${db_path:-}" ]; then
  db_path="${db_path%%\?*}"
  db_dir=$(dirname "$db_path")
fi

dirs="${DATA_DIR:-/app/data} ${CACHE_DIR:-/app/cache} $db_dir"

for dir in $dirs; do
  mkdir -p "$dir"
  if [ -n "$(find "$dir" ! -user "$APP_UID" -print -quit 2>/dev/null)" ]; then
    echo "entrypoint: handing $dir to the app user"
    chown -R app:app "$dir" 2>/dev/null || true
  fi
done

# Every directory and the files in it must be writable by `app` (SQLite also
# writes -wal/-shm next to the database), otherwise stay root.
can_drop=1
for dir in $dirs; do
  if ! setpriv --reuid=app --regid=app --init-groups -- sh -c '
      d="$1"
      [ -w "$d" ] || exit 1
      for f in "$d"/*; do
        [ -e "$f" ] || continue
        [ -w "$f" ] || exit 1
      done' sh "$dir"; then
    echo "entrypoint: WARNING: $dir is not writable by the app user; running as root" >&2
    can_drop=0
  fi
done

if [ "$can_drop" = "1" ]; then
  exec setpriv --reuid=app --regid=app --init-groups -- "$@"
fi
exec "$@"
