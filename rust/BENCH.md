# Benchmark: Python original vs the Rust build (2026-11-29)

Measured with `rust/tools/bench.py -n 30 --real-clock` on the developer machine (Windows 11, release build), both
servers on their own copy of the 3-year `perf/perf.db` seed, sequential keep-alive requests after a warm-up, the same GET
endpoints as `perf/test_perf_endpoints.py`. `--real-clock` runs the original without freezegun (which slows it down); the
seed data ends 2026-06-23, so endpoints with date windows do less work than they would on current data. Same-session,
same-machine numbers: use them as a ratio, not as absolutes. Bodies were compared too (the only difference is a
clock-derived timestamp in `/season-plan`). Not measured: AI calls, Garmin sync (network-bound), the scheduler.

| endpoint | status | python median ms | python p95 | rust median ms | rust p95 | speed-up (median) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| /api/v1/me | 200 | 1.3 | 1.4 | 0.2 | 0.2 | 7.5x |
| /api/v1/today | 200 | 21.8 | 23.8 | 7.1 | 7.8 | 3.1x |
| /api/v1/training-load | 200 | 16.3 | 17.9 | 10.3 | 12.5 | 1.6x |
| /api/v1/wellness-trends | 200 | 6.1 | 6.3 | 2.8 | 3.5 | 2.2x |
| /api/v1/activities | 200 | 17.3 | 18.8 | 2.7 | 2.8 | 6.4x |
| /api/v1/activities/877 | 200 | 6.2 | 6.8 | 2.0 | 2.2 | 3.1x |
| /api/v1/daily-summaries | 200 | 4.4 | 4.7 | 1.5 | 1.6 | 2.9x |
| /api/v1/daily-summaries/1095 | 200 | 8.4 | 9.0 | 3.4 | 5.1 | 2.5x |
| /api/v1/calendar | 200 | 10.1 | 10.8 | 2.3 | 2.3 | 4.5x |
| /api/v1/calendar/week | 200 | 8.0 | 8.3 | 1.0 | 1.1 | 7.9x |
| /api/v1/calendar-events/73 | 200 | 2.4 | 2.6 | 0.4 | 0.5 | 5.8x |
| /api/v1/insights | 200 | 4.8 | 5.4 | 2.0 | 2.1 | 2.3x |
| /api/v1/settings | 200 | 2.7 | 3.4 | 0.6 | 0.6 | 4.9x |
| /api/v1/ai-config | 200 | 2.5 | 2.8 | 0.4 | 0.5 | 6.2x |
| /api/v1/athlete-profile | 200 | 2.1 | 2.5 | 0.4 | 0.5 | 5.3x |
| /api/v1/zones | 200 | 2.6 | 2.9 | 0.6 | 0.7 | 4.6x |
| /api/v1/threshold-estimate | 200 | 17.7 | 18.9 | 7.3 | 9.8 | 2.4x |
| /api/v1/performance-curve | 200 | 6.8 | 7.6 | 3.0 | 4.2 | 2.3x |
| /api/v1/intensity-trends | 200 | 7.0 | 7.4 | 3.1 | 4.1 | 2.2x |
| /api/v1/aerobic-trends | 200 | 37.7 | 41.2 | 13.0 | 13.6 | 2.9x |
| /api/v1/personal-records | 200 | 23.4 | 32.2 | 11.7 | 14.5 | 2.0x |
| /api/v1/training-plan | 200 | 115.8 | 121.6 | 52.8 | 59.2 | 2.2x |
| /api/v1/season-plan | 200 | 2.4 | 2.7 | 0.4 | 0.5 | 5.6x |
| /api/v1/chat | 200 | 2.0 | 2.3 | 0.3 | 0.3 | 6.7x |
| /api/v1/coach-memory | 200 | 1.8 | 2.0 | 0.3 | 0.4 | 5.7x |
| /api/v1/export/activities | 200 | 49.4 | 52.7 | 20.4 | 25.9 | 2.4x |
| / | 200 | 1.8 | 2.1 | 1.3 | 1.8 | 1.4x |
| /static/manifest.json | 200 | 2.2 | 2.4 | 1.7 | 2.2 | 1.3x |

Geometric-mean speed-up (median latency): **3.4x** over 28 endpoints, n=30 each.
Burst (8 threads, 80 requests, activities list): python 31 req/s, rust 356 req/s.
Resident memory after the run (process tree): python 202 MB, rust 75 MB.
