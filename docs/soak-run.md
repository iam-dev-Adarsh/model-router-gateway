# Soak and failure run

Run date: 2027-01-02 08:36:43 UTC

Setup:

- Gateway from `target/release/gateway` with `config/router.toml` (dev key limit raised in a temp copy so the run is not rate limited).
- Three mock backends on ports 9001, 9002 and 9003, latency 20 ms per reply.
- Mock-a set to `error_rate 1.0` through `POST http://127.0.0.1:9001/control` before the run starts.
- `scripts/soak_run.sh`: 9600 requests paced at 16 requests/s for 600 s, non-stream chat completions on alias `chat-default`.
- Queue depth and gateway RSS sampled once a second (583 samples).

| Metric | Value |
| --- | --- |
| Requests sent | 9600 |
| Requests finished | 9600 |
| Success count (HTTP 200) | 9600 |
| Error count | 0 |
| Success rate | 100.00% |
| Throughput | 15.98 requests/s |
| Wall time | 600.883 s |
| Latency p50 | 22.7 ms |
| Latency p95 | 23.4 ms |
| Latency p99 | 24.1 ms |
| Retries (sum of retries over requests) | 28 |
| Requests with at least one retry | 28 |
| Requests with fallbacks_tried | 28 |
| Backends skipped with breaker open | 9554 |
| Breaker change log lines | 45 |
| Breaker open events | 22 |
| Breaker close events | 2 |
| Breaker half-open probes | 21 |
| Queue high water mark (waiting) | 0 |
| Queue high water mark (active) | 1 |
| Gateway RSS at end | 7.1 MB (7296 kB from ps) |
| Gateway RSS peak sample | 7.1 MB |
| Request log lines | 9600 |

Failed status counts: none

Breaker open and close times:

- First events: t=+0.35s mock-a closed -> open; t=+5.39s mock-a open -> half-open; t=+5.41s mock-a half-open -> open; t=+15.45s mock-a open -> half-open; t=+15.54s mock-a half-open -> open; t=+35.58s mock-a open -> half-open; t=+35.66s mock-a half-open -> open; t=+75.70s mock-a open -> half-open; t=+75.73s mock-a half-open -> open; t=+115.77s mock-a open -> half-open; t=+115.80s mock-a half-open -> closed; t=+116.04s mock-a closed -> open; t=+121.08s mock-a open -> half-open; t=+121.16s mock-a half-open -> open; t=+131.20s mock-a open -> half-open; t=+131.29s mock-a half-open -> open; t=+151.33s mock-a open -> half-open; t=+151.35s mock-a half-open -> open; t=+191.40s mock-a open -> half-open; t=+191.48s mock-a half-open -> open; t=+231.52s mock-a open -> half-open; t=+231.60s mock-a half-open -> open; t=+271.64s mock-a open -> half-open; t=+271.67s mock-a half-open -> open; t=+311.72s mock-a open -> half-open; t=+311.80s mock-a half-open -> open; t=+351.84s mock-a open -> half-open; t=+351.92s mock-a half-open -> open; t=+391.96s mock-a open -> half-open; t=+391.99s mock-a half-open -> open; t=+432.03s mock-a open -> half-open; t=+432.07s mock-a half-open -> closed; t=+432.30s mock-a closed -> open; t=+437.34s mock-a open -> half-open; t=+437.42s mock-a half-open -> open; t=+447.46s mock-a open -> half-open; t=+447.55s mock-a half-open -> open; t=+467.59s mock-a open -> half-open; t=+467.61s mock-a half-open -> open; t=+507.65s mock-a open -> half-open; t=+507.74s mock-a half-open -> open; t=+547.78s mock-a open -> half-open; t=+547.86s mock-a half-open -> open; t=+587.90s mock-a open -> half-open; t=+587.93s mock-a half-open -> open; 
- Last event: t=+587.93s mock-a half-open -> open

Notes:

- Latency is client side `curl time_total` for successful requests, in milliseconds.
- Percentiles use nearest rank over the successful request latencies.
- mock-a fails every request, so the breaker opens, skips mock-a while open, probes it half-open and opens again when the probe fails. Requests fall back to mock-b or mock-c on the same request.
- Queue samples come from `router_queue_depth` on `/metrics`. RSS comes from `ps -o rss` on the gateway process.
- Success rate target is 99 percent or better. This run: 100.00 percent.
