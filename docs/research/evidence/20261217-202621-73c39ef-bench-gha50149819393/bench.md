# pg_kv benchmark — 20261217-202621

PostgreSQL 18.7 (Debian 18.7-1.pgdg13+5), Redis 8.12.2 and Valkey 8.1.13, each server limited to 2 CPUs; clients in separate
2-CPU containers over the compose network. Host: GitHub Actions ubuntu-24.04 runner, 4 CPUs (Intel(R) Xeon(R) 6975P-C).
16 clients / 2 client threads, 100k keys, 64-byte values, 50k sorted-set members.
Median of 3 rounds (15s per Postgres run, 600000 requests per Redis/Valkey test).
Postgres latencies: percentiles of a 10 % sample of the transactions.

## Throughput over the network (ops/s)

| Operation | pg_kv | UNLOGGED table | Redis | Valkey | pg_kv / UNLOGGED |
|---|---:|---:|---:|---:|---:|
| SET | 144552 | 68800 | 150038 | 160000 | 2.1× |
| GET | 143965 | 93722 | 150038 | 159957 | 1.5× |
| INCR | 143516 | 63647 | 160043 | 171380 | 2.3× |
| ZADD | 98979 | 53324 | 141210 | 126289 | 1.9× |
| PFADD | 139713 | — | 171478 | 184615 | — |

## Latency p50 / p99 (ms)

| Operation | pg_kv | UNLOGGED table | Redis | Valkey |
|---|---:|---:|---:|---:|
| SET | 0.080 / 0.217 | 0.136 / 0.448 | 0.095 / 0.151 | 0.087 / 0.159 |
| GET | 0.080 / 0.214 | 0.107 / 0.327 | 0.095 / 0.167 | 0.087 / 0.151 |
| INCR | 0.081 / 0.218 | 0.144 / 0.483 | 0.087 / 0.151 | 0.087 / 0.159 |
| ZADD | 0.066 / 0.836 | 0.162 / 0.616 | 0.103 / 0.175 | 0.111 / 0.207 |
| PFADD | 0.083 / 0.224 | — / — | 0.079 / 0.143 | 0.079 / 0.143 |

## Server-side cost per operation (no network; one statement + commit each)

```
    SET   pg_kv        2090 ns/op
    SET   unlogged     9068 ns/op
    GET   pg_kv        2101 ns/op
    GET   unlogged     5757 ns/op
    INCR  pg_kv        2113 ns/op
    INCR  unlogged     8987 ns/op
```

## Storage after the runs

- pg_kv: 198481 entries in 167 MB of fixed shared memory (does not grow with updates, nothing to vacuum)
- cache_unlogged: 18 MB (live 100000, dead 0, autovacuum runs 2)
- counters_unlogged: 11 MB (live 100000, dead 14289, autovacuum runs 1)
- zset_unlogged: 86 MB (live 46900, dead 683332, autovacuum runs 2)

