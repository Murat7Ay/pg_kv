# pg_kv regression check — 20261217-203528

Current tree (73c39ef) vs v0.1.0 (bf45bbf), PostgreSQL 18.7 (Debian 18.7-1.pgdg13+5), each server limited to 2 CPUs, pgbench in a
separate 2-CPU container. Host: GitHub Actions ubuntu-24.04 runner, 4 CPUs. 16 clients, 15s per run,
median of 3 alternating rounds. Flagged: more than 10 % worse.

| Operation | ops/s now | ops/s v0.1.0 | Δ | p99 ms now | p99 ms v0.1.0 | Δ |
|---|---:|---:|---:|---:|---:|---:|
| SET | 144113 | 146210 | -1.4 % | 0.218 | 0.219 | -0.5 % |
| GET | 145222 | 146552 | -0.9 % | 0.217 | 0.216 | +0.5 % |
| INCR | 144394 | 146873 | -1.7 % | 0.225 | 0.215 | +4.7 % |
| ZADD | 101223 | 103299 | -2.0 % | 0.803 | 0.853 | -5.9 % |

Server-side cost per operation (no network; one statement + commit each):

| Operation | ns/op now | ns/op v0.1.0 | Δ |
|---|---:|---:|---:|
| SET | 2057 | 2053 | +0.2 % |
| GET | 2001 | 2047 | -2.2 % |
| INCR | 2047 | 2029 | +0.9 % |

