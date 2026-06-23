# RFC 10008 QUERY method cache demo (axum)

A minimal axum demo that reproduces the **caching strategy** of
[RFC 10008 — The HTTP QUERY Method](https://www.rfc-editor.org/rfc/rfc10008.html).

*(日本語版: [README.ja.md](./README.ja.md))*

QUERY is a "safe, idempotent request that carries a body", filling the gap between
GET and POST. Because it has a body, caching works differently from GET, and the RFC
specifies the following:

| RFC point | Implementation here |
|---|---|
| §2.7 The response is cacheable | Cached in an in-memory `HashMap` |
| The cache key is built from the **request body + metadata (Content-Type)** | `cache_key()` hashes `media_type_base + normalized body` with sha256 |
| Caches **may normalize insignificant differences** when building the key (strip content-encoding / `+json`-style conventions / semantic normalization based on Content-Type) | `normalize()` parses JSON and re-serializes it to absorb key-order and whitespace differences |
| Clients can suppress normalization with `no-transform` | Skips normalization when `Cache-Control: no-transform` is present |
| The server may advertise the **URI of an equivalent resource via Location**, so clients can repeat the query with a body-less GET | Returns `Location: /search/{id}`; `GET /search/{id}` serves the same result |

## Run

```sh
cargo run
# listening on http://127.0.0.1:3000
```

Headers used to make the behavior observable:

- `X-Cache: HIT | MISS`
- `X-Cache-Key`: the cache key (sha256) computed after normalization
- `X-Computation-Count`: how many times the server ran the "expensive search" (does **not** increase on a cache hit)
- `Cache-Control` / `Age` / `Location`

## Try it (curl supports `-X QUERY`)

```sh
# 1) First call -> MISS, computation-count increases
curl -i -X QUERY localhost:3000/search \
  -H 'content-type: application/json' -d '{"q":"rust","tags":["web"]}'

# 2) Same query with different key order / whitespace -> same X-Cache-Key thanks to
#    normalization -> HIT (count does not increase)
curl -i -X QUERY localhost:3000/search \
  -H 'content-type: application/json' -d '{ "tags": ["web"] ,  "q": "rust" }'

# 3) With no-transform, no normalization -> different key -> MISS
curl -i -X QUERY localhost:3000/search \
  -H 'content-type: application/json' -H 'cache-control: no-transform' \
  -d '{ "tags": ["web"] ,  "q": "rust" }'

# 4) Follow the Location with a body-less GET -> same result (HIT)
curl -i localhost:3000/search/<id returned in Location>
```

> The media type is part of the cache key, so different Content-Types such as
> `application/json` and `application/vnd.search+json` produce different keys / separate
> caches. The `+json` rule kicks in to "parse the body as JSON and normalize it".

## Simplifications in this demo

This is a demo for understanding the spec, not for production, so the following are
intentionally cut:

- The cache is a single-process in-memory map (entries go stale after `MAX_AGE` seconds → recomputed).
- The "expensive search" is faked with a 300ms sleep plus a small fixed dataset.
- `/search` also accepts POST so you can try it with tools that lack QUERY support.
- Content-encoding stripping (gzip, etc.) is not implemented; normalization only covers JSON key order and whitespace.
