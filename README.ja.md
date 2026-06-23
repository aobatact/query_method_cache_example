# RFC 10008 QUERY method cache demo (axum)

[RFC 10008 — The HTTP QUERY Method](https://www.rfc-editor.org/rfc/rfc10008.html) の
**キャッシュ戦略**を axum で再現する最小デモです。

*(English: [README.md](./README.md))*

QUERY は「ボディを持つ安全・冪等なリクエスト」で、GET と POST の中間を埋めるメソッドです。
ボディを持つためキャッシュの考え方が GET と変わり、RFC は以下を定めています。

| RFC のポイント | このデモでの実装 |
|---|---|
| §2.7 レスポンスはキャッシュ可能 | インメモリ `HashMap` にキャッシュ |
| キャッシュキーは **リクエストボディ + メタデータ(Content-Type)** から作る | `cache_key()` が `media_type_base + 正規化済みボディ` を sha256 |
| キー生成時に**意味のない差を正規化**してよい（content-encoding 除去 / `+json` 等の規約 / Content-Type に基づく意味的正規化） | `normalize()` が JSON を parse→再シリアライズしてキー順・空白差を吸収 |
| クライアントは `no-transform` で正規化を抑止できる | `Cache-Control: no-transform` を見て正規化をスキップ |
| サーバは **Location で等価リソースの URI** を案内でき、以降クライアントはボディ無しの GET で繰り返せる | `Location: /search/{id}` を返し、`GET /search/{id}` で同じ結果を返す |

## 動かす

```sh
cargo run
# listening on http://127.0.0.1:3000
```

レスポンスの可視化用ヘッダ:

- `X-Cache: HIT | MISS`
- `X-Cache-Key`: 正規化後に算出したキャッシュキー(sha256)
- `X-Computation-Count`: サーバが「重い検索」を実行した累計回数（キャッシュが効くと**増えない**）
- `Cache-Control` / `Age` / `Location`

## 試す（curl は `-X QUERY` が使える）

```sh
# 1) 初回 → MISS、computation-count が増える
curl -i -X QUERY localhost:3000/search \
  -H 'content-type: application/json' -d '{"q":"rust","tags":["web"]}'

# 2) キー順・空白を変えても 正規化により同じ X-Cache-Key → HIT（count は増えない）
curl -i -X QUERY localhost:3000/search \
  -H 'content-type: application/json' -d '{ "tags": ["web"] ,  "q": "rust" }'

# 3) no-transform を付けると正規化されず別キー → MISS
curl -i -X QUERY localhost:3000/search \
  -H 'content-type: application/json' -H 'cache-control: no-transform' \
  -d '{ "tags": ["web"] ,  "q": "rust" }'

# 4) QUERY が返した Location を、ボディ無しの GET で叩く → 同じ結果（HIT）
curl -i localhost:3000/search/<Location で返った id>
```

> メディアタイプもキャッシュキーの一部なので、`application/json` と
> `application/vnd.search+json` のように Content-Type が異なれば別キー = 別キャッシュになります。
> `+json` の正規化は「ボディを JSON としてパースして正規化する」ために効きます。

## このデモの単純化

実運用ではなく仕様理解のためのデモなので、以下は割り切っています。

- キャッシュは単一プロセスのインメモリ（`MAX_AGE` 秒で stale → 再計算）。
- 「重い検索」は 300ms の sleep + 小さな固定データセットで模擬。
- QUERY 非対応ツールでも試せるよう `/search` は POST も受け付ける。
- content-encoding の除去（gzip 等）は未実装。正規化は JSON のキー順・空白のみ。
