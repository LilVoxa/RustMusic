#!/usr/bin/env bash
# Smoke test of the built server: started with no configuration except RUSTMUSIC_ONLINE=false
# and a free port, it must answer /health with the expected version, refuse a foreign Host
# header and list an empty folder.
#
# Usage: smoke-test-server.sh <program> <expected version> [arguments...]
# for example `smoke-test-server.sh target/debug/rustmusic 1.0.0 --server`, or a
# rustmusic-server program without arguments.
set -euo pipefail

binary=$1
version=$2
shift 2
case "$binary" in
  /*) ;;
  *) binary="$PWD/$binary" ;;
esac
work=$(mktemp -d)
cd "$work" # an empty folder, so no .env file is read
mkdir empty
folder="$work/empty"
if [ "${RUNNER_OS:-}" = "Windows" ]; then folder=$(cygpath -w "$folder"); fi

echo "--- without configuration, online extras off"
python=python3
if [ "${RUNNER_OS:-}" = "Windows" ]; then python=python; fi
port=$("$python" -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
RUSTMUSIC_ONLINE=false RUSTMUSIC_PORT="$port" "$binary" "$@" > server.log 2>&1 &
pid=$!
stop() {
  kill "$pid" 2>/dev/null || true
  if [ "${RUNNER_OS:-}" = "Windows" ]; then
    taskkill //F //IM "$(basename "$binary")" >/dev/null 2>&1 || true
  else
    # An AppImage starts the program as a child of its runtime: stop that one as well.
    pkill -f -- "usr/bin/rustmusic $*" 2>/dev/null || true
  fi
  wait "$pid" 2>/dev/null || true
  echo "--- server log"
  cat server.log
}
trap stop EXIT

url="http://127.0.0.1:$port"
# Up to 90 seconds: a slow runner may take a while to start the program (an AppImage
# unpacks itself first). A server that stopped is reported at once.
for _ in $(seq 1 90); do
  if curl -fsS -o /dev/null "$url/health" 2>/dev/null; then break; fi
  if ! kill -0 "$pid" 2>/dev/null; then
    echo "::error::the server stopped before it answered"
    exit 1
  fi
  sleep 1
done
code=$(curl -sS -o health.json -w '%{http_code}' "$url/health")
body=$(cat health.json)
echo "GET /health: $code $body"
[ "$code" = "200" ]
[ "$body" = "{\"status\":\"ok\",\"version\":\"$version\",\"online\":false}" ]

code=$(curl -sS -o host.json -w '%{http_code}' -H "Host: evil.example:$port" "$url/health")
echo "GET /health with a foreign Host: $code $(cat host.json)"
[ "$code" = "403" ]

code=$(curl -sS -o tracks.json -w '%{http_code}' -G --data-urlencode "path=$folder" "$url/tracks")
body=$(cat tracks.json)
echo "GET /tracks of an empty folder ($folder): $code $body"
[ "$code" = "200" ]
[ "$body" = '{"tracks":[],"skipped":[]}' ]
echo "smoke test passed"
