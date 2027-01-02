#!/bin/sh
# Start the three mock backends and the gateway, wait until the gateway answers,
# then start nginx on port 8080 in the foreground.
# Modal opens the public HTTPS link only after port 8080 accepts connections,
# so the first request never reaches nginx before the gateway is ready.
set -e
cd /app

/app/target/release/mock-backend --name mock-a --port 9001 --latency-ms 20 >/tmp/mock-a.log 2>&1 &
/app/target/release/mock-backend --name mock-b --port 9002 --latency-ms 20 >/tmp/mock-b.log 2>&1 &
/app/target/release/mock-backend --name mock-c --port 9003 --latency-ms 20 >/tmp/mock-c.log 2>&1 &

/app/target/release/gateway --config /app/config/router.toml >/tmp/gateway.log 2>&1 &

i=0
while [ "$i" -lt 100 ]; do
  if curl -fsS -m 1 http://127.0.0.1:8081/healthz >/dev/null 2>&1; then
    break
  fi
  i=$((i + 1))
  sleep 0.1
done

rm -f /etc/nginx/sites-enabled/default
exec nginx -g "daemon off;"
