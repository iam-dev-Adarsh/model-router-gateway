# Design decisions a reviewer will ask about

## Why a bounded queue with 503 instead of an unbounded queue

The gateway accepts up to `limits.max_concurrent` running requests and up to
`limits.queue_size` waiting requests. When the waiting list is full, the next
request gets 503 `queue_full` with `Retry-After`; when it waits longer than
`limits.queue_timeout_ms`, it gets 503 `queue_timeout`. An unbounded queue
would hide an overload: memory grows with each waiting request, latency grows
without limit, and clients time out while holding connections. A fixed bound
keeps memory flat and tells the caller to retry later.

## Why fixed minute and UTC day windows for limits

Request and token limits use aligned clock minutes (00 to 59 seconds of each
minute in UTC), and the daily token quota uses the UTC calendar day. The
window end is the same for all keys, so the reset time is easy to show in the
429 body and on the admin page. A sliding window stores one timestamp per
request and needs more memory, and the gain is small for this use. UTC days
avoid daylight saving changes and match the `days` entries in the usage
totals.

## Why breakers and retries are separate

A retry is a second attempt for the request in front of us. A breaker is what
the gateway knows about a backend across many requests. The breaker records
failures from requests and health checks, opens after `max_failures`, skips
that backend while open and sends one half-open probe later. Retries then
move to the next backend in the plan with backoff. If retries were the only
mechanism, every request would keep hitting a dead backend and wait on
timeouts. If the breaker were the only mechanism, a single short glitch would
mark a backend bad with no second try. Together, retries recover one bad
attempt and the breaker keeps later requests away from a backend that stays
down.

## Why config snapshots per request

The running config sits behind a read-write lock as an `Arc<RuntimeConfig>`
with a generation number. A request takes one snapshot at the start and uses
it for routing, backend URLs, backend keys, timeouts, retry settings and limit
values. A SIGHUP reload builds a new generation and swaps the pointer. An
in-flight request never sees half of the old config and half of the new one,
and a reload does not wait for requests to finish. Rate limit counters,
usage totals and breaker state are kept outside the snapshot on purpose, so a
reload does not reset them.

## Why counters are in memory for now

All state (rate limit windows, daily quotas, usage totals, metrics, decision
history, breakers and admin sessions) lives in the gateway process. This
keeps the service to one binary with no database, and a restart starts from
zero. The cost is that limits and usage reset on restart and are not shared
between two gateway instances. The code keeps these values behind small
modules (`limits`, `usage`, `metrics`, `decision`) so a shared store can
replace them later without a change to the HTTP layer.

## Why plain HTTP behind a proxy

The gateway listens on plain HTTP and leaves TLS, host names and certificates
to a reverse proxy in front of it. TLS in Rust would add certificate loading,
renewal and cipher setup to a service whose job is routing, and local runs
and the mock backends stay simple. One result is that the admin cookie cannot
be marked `Secure`: the gateway does not know if the client reached it over
HTTPS. Put the gateway behind a TLS proxy before it is exposed outside a
trusted network, and add the `Secure` attribute there if the proxy rewrites
cookies.
