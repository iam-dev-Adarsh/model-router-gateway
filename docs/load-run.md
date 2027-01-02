# Load run

Run date: 2027-01-02 07:22:37 UTC

Setup:

- Gateway from `target/release/gateway` with `config/router.toml` (dev key limit raised in a temp copy so the run is not rate limited).
- Three mock backends on ports 9001, 9002 and 9003, latency 20 ms per reply.
- Mock-a set to `error_rate 1.0` through `POST http://127.0.0.1:9001/control` before the run starts.
- `scripts/load_run.sh`: 300 requests, concurrency 16, non-stream chat completions on alias `chat-default`.

| Metric | Value |
| --- | --- |
| Requests sent | 300 |
| Success count (HTTP 200) | 300 |
| Failed count | 0 |
| Success rate | 100.00% |
| Throughput | 280.1 requests/s |
| Wall time | 1.071 s |
| Latency p50 | 22.4 ms |
| Latency p95 | 40.0 ms |
| Latency p99 | 74.4 ms |
| Retries (sum of retries over requests) | 6 |
| Requests with at least one retry | 6 |
| Requests with fallbacks_tried | 6 |
| Backends skipped with breaker open | 288 |
| Breaker change log lines | 1 |
| Request log lines | 300 |

Failed status counts: none

Notes:

- Latency is client side `curl time_total` for successful requests, in milliseconds.
- Percentiles use nearest rank over the successful request latencies.
- A retry is one failed attempt before the final attempt. mock-a fails first, then the request falls back to mock-b or mock-c on the same request.
- Success rate target is 99 percent or better. This run: 100.00 percent.
