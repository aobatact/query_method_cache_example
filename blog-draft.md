# 検索 API は GET か POST か問題に終止符？ HTTP QUERY のキャッシュを axum で動かして理解する

<!--
構成メモ（公開前に消す）
- タイプ: 入門・解説系（軽く考察）
- 核: GET/POST の間を埋める QUERY が、なぜ・どうキャッシュできるのか
- 読者: 入門〜中級者（GET/POST は使うが安全性・冪等性・キャッシュ制御は曖昧）
- メリット: 知識獲得（RFC を動くコードで腹落ち）
- 差別化: ①動く axum デモ ②正規化・no-transform・Location まで深掘り
- ゴール: QUERY の存在とキャッシュの仕組みを自分の言葉で説明できる
- 一人称限定（「私の経験では／私のチームでは」）と検証環境の明記を忘れない
-->

## 冒頭：検索 API は GET か POST か、で毎回悩んでいた

<!--
- 「GET だとボディが送れない／URL が長くなる」「POST だとキャッシュも冪等性も失う」というあるある
- そこに RFC 10008 QUERY という"第三の選択肢"が出た、という驚きから入る
- 自分が実際にどう悩んだか、一次体験を一人称で
-->

検索系のAPIを実装するに当たって、問題になるのはメソッドをどうするかです。
安全性、冪等性やキャッシュができることからGETにしたくなりますが、
その時にはボディが送れないという大きな問題があります。
クエリパラメータに含めることができますが、クエリパラメータではURLに情報が出てしまうことや、
URL自体が長くなってしまうという問題があります。

ボディを送るためにPOSTにしたりすることもありますが、
安全性も冪等性も保証せず、キャッシュもできないという問題があります。

そこで提唱されたのが、QUERY メソッドです。
一時期は SEARCH メソッドとして提唱されていました。
そんな QUERYメソッドのキャッシュ戦略を見ていきましょう。

## この記事で分かること

この記事は、GET / POST は普段から使うけれど、安全性・冪等性・キャッシュ制御まではあまり意識していない、という入門〜中級の方を対象にしています。RFC を読むだけだと腹落ちしにくい「QUERY のキャッシュの仕組み」を、axum で書いた動くデモで確かめながら理解していきます。

具体的には、次のことが分かります。

- QUERY メソッドが GET / POST のどの隙間を埋めるメソッドなのか
- なぜボディを持つと、GET のように URL だけではキャッシュできないのか
- ボディと Content-Type からキャッシュキーを作り、正規化でキーを安定させる方法（`no-transform` での制御も含む）
- `Location` で「ボディ無しの GET」に橋渡しして、既存の CDN に乗せる流れ

読み終えると、QUERY メソッドの存在と「なぜ・どうキャッシュできるのか」を、自分の言葉で説明できるようになるはずです。

## QUERY メソッドとは何か

<!--
- 「ボディを持つ、安全・冪等なリクエスト」= GET と POST の中間
- GET / POST / QUERY を1枚の表で比較（ボディ有無・安全性・冪等性・キャッシュ可否）
- RFC 10008 の位置づけ（発行年・一次ソースへのリンク）
-->

QUERY メソッドは RFC 10008（2026年6月発行）で策定された新しい仕様です！
これはボディを持てる GET メソッドという感じになっていて、
安全性と冪等性、それからキャッシュもできるようになっています。

冒頭の「GET か POST か」を表にすると、QUERY がちょうど両者の隙間を埋めるメソッドだと分かります。

| メソッド | ボディ | 安全 | 冪等 | キャッシュ |
|---|---|---|---|---|
| GET | ✗ | ✓ | ✓ | ✓ |
| POST | ✓ | ✗ | ✗ | ✗（基本） |
| QUERY | ✓ | ✓ | ✓ | ✓ |

GET の「安全・冪等・キャッシュ可」はそのままに、POST の「ボディを送れる」を足したのが QUERY、というイメージです。

## なぜ QUERY はキャッシュが難しいのか

<!--
- GET はキャッシュキー = URL。QUERY はボディがあるのでそれだけでは決まらない
- RFC §2.7: キャッシュキーは「リクエストボディ + メタデータ(Content-Type)」から作る
- ここが GET と決定的に違うポイント、というつかみ
-->

GETでのキャッシュは基本的にはURLを見れば良かったです。
クエリパラメータの様な形でURLにクエリの情報が含まれていたからです。
ただ、QUERYの場合は、ボディまで見る必要があります。
またボディに含めるということは任意の形の情報でAPIに投げることができるので
それに合わせたキャッシュを考えないといけないです。

<!--ETAG、IF-NONE-MATCH を使う方法もありますが、ヘッダーだけで済みました。-->


## 動かして確かめる：axum で最小デモを書いた

<!--
- 検証環境を明記（Rust / axum のバージョン、RFC 10008）
- 何を可視化したか: X-Cache(HIT/MISS) / X-Cache-Key / X-Computation-Count
- cargo run → curl で叩く（コピペできるコマンド）
- 数値フック案: HIT 時は重い検索（300ms 模擬）を 0 回でスキップ／何回叩いても computation-count は 1 のまま
-->

このキャッシュの挙動を理解するために、簡単なデモを作ってみました！
axum 0.8 で QUERY メソッドのルートを入れたデモサーバーを作りました。
ボディにリクエストがあり、それをもって検索して、返却するような感じになります。

検証環境は Rust（edition 2024）/ axum 0.8 / RFC 10008（2026年6月発行）です。
挙動が見えるように、レスポンスには次のヘッダを付けています。

- `X-Cache`: HIT / MISS
- `X-Cache-Key`: 正規化後に算出したキャッシュキー（sha256）
- `X-Computation-Count`: サーバが「重い検索」（300ms 模擬）を実行した累計回数。キャッシュが効くと増えません

`cargo run` で起動して、まずは普通に QUERY を投げてみます。キャッシュが無いので `X-Cache: MISS`、検索が走って `X-Computation-Count` が増えます。

```console
$ curl -s -i -X QUERY localhost:3000/search \
       -H 'content-type: application/json' \
       -d '{"q":"rust","tags":["web"]}'
HTTP/1.1 200 OK
cache-control: max-age=30
age: 0
location: /search/51268f8e4ac13009
x-cache: MISS
x-cache-key: 51268f8e4ac130093b15cafe709abdbc2714c2e49aed104ae0ba5b11a81a4ea4
x-computation-count: 1
```

同じボディをもう一度投げると、今度は検索を走らせずにキャッシュから返ります。`X-Computation-Count` は `1` のまま増えません。

```console
$ curl -s -i -X QUERY localhost:3000/search \
       -H 'content-type: application/json' \
       -d '{"q":"rust","tags":["web"]}'
HTTP/1.1 200 OK
x-cache: HIT
x-cache-key: 51268f8e4ac130093b15cafe709abdbc2714c2e49aed104ae0ba5b11a81a4ea4
x-computation-count: 1
```


## 仕組み①：ボディから作るキャッシュキー

<!--
- cache_key() = media_type_base + 正規化済みボディ を sha256
- 該当コード抜粋（短く）
- curl 実演: 初回は MISS、computation-count が増える
-->

メディアタイプ（`Content-Type` から取り出した値）とボディのハッシュからキャッシュキーを作ります。
これによって次回以降にクエリの代わりにキャッシュから取り出すということを模しています。

例えばJSONしか受け付けないということがあればボディだけでキャッシュしても良いと思います。

```rust
/// content + metadata(メディアタイプ) から sha256 のキャッシュキーを作る。
fn cache_key(content_type: &str, normalized: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(media_type_base(content_type).as_bytes());
    h.update(b"\n");
    h.update(normalized);
    format!("{:x}", h.finalize())
}

/// "application/json; charset=utf-8" -> "application/json"
fn media_type_base(content_type: &str) -> String {
    content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}
```

ハンドラ側では、リクエストの Content-Type とボディ（正規化後）からキーを作り、
その先頭を Location 用の等価リソース ID として使っています。

```rust
let content_type = headers
    .get(header::CONTENT_TYPE)
    .and_then(|v| v.to_str().ok())
    .unwrap_or("application/octet-stream")
    .to_string();

// §2.7: cache key は content + metadata から作る。
let allow_transform = !request_has_no_transform(&headers);
let normalized = normalize(&content_type, &body, allow_transform);
let key = cache_key(&content_type, &normalized);
let id = key[..16].to_string(); // Location 用の短い等価リソース ID
```

## 仕組み②：意味のない差を吸収する「正規化」

<!--
- JSON のキー順・空白差を parse→再シリアライズで吸収（serde_json の Map がソートされる話）
- curl 実演: キー順を変えても同じ X-Cache-Key で HIT（before/after で見せる）
-->

ボディのハッシュを作る前に、JSONを正規化することで、同じオブジェクトに対するリクエストで同じハッシュ値になるようにしました。
serde_jsonは、preserve_orderのフィーチャーフラグを付けなければソートされるので一度パースしてからシリアライズしてハッシュが取られています。

```rust
/// §2.7: cache key 用の正規化。JSON 系なら parse→再シリアライズして
/// キー順・空白などの「意味のない差」を取り除く。serde_json の Map は既定で
/// キーがソートされる(BTreeMap)ため、これだけでキー順が正規化される。
fn normalize(content_type: &str, body: &[u8], allow_transform: bool) -> Vec<u8> {
    if allow_transform && is_json(content_type) {
        if let Ok(v) = serde_json::from_slice::<Value>(body) {
            if let Ok(canonical) = serde_json::to_vec(&v) {
                return canonical;
            }
        }
    }
    body.to_vec()
}

/// application/json も application/foo+json も JSON 扱い("+json" suffix ルール)。
fn is_json(content_type: &str) -> bool {
    media_type_base(content_type).contains("json")
}
```

実際に、さっきと**キーの順番と空白を変えた**ボディを投げてみます。意味は同じなので、正規化によって同じ `X-Cache-Key` になり、`X-Cache: HIT`、`X-Computation-Count` も増えません。

```console
$ curl -s -i -X QUERY localhost:3000/search \
       -H 'content-type: application/json' \
       -d '{ "tags": ["web"] , "q": "rust" }'
HTTP/1.1 200 OK
x-cache: HIT
x-cache-key: 51268f8e4ac130093b15cafe709abdbc2714c2e49aed104ae0ba5b11a81a4ea4
x-computation-count: 1
```

## 仕組み③：no-transform で正規化を止める

<!--
- クライアントが正規化を抑止したいケース
- curl 実演: no-transform を付けると別キー＝MISS になる
-->

時には正規化してほしくないこともあります。
リクエスト側で no-transformを入れると正規化されないようになっています。

```rust
fn request_has_no_transform(headers: &HeaderMap) -> bool {
    headers
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_ascii_lowercase().contains("no-transform"))
        .unwrap_or(false)
}
```

このフラグを `normalize()` に渡しているので、`no-transform` が付くと
パース→再シリアライズを通さず、ボディがそのままキーになります。
結果としてキー順や空白の違いがそのまま別キー = MISS になります。

さっき HIT したのと**同じ内容**でも、`cache-control: no-transform` を付けると正規化が止まるので、`X-Cache-Key` が変わって `X-Cache: MISS`、`X-Computation-Count` も増えます。

```console
$ curl -s -i -X QUERY localhost:3000/search \
       -H 'content-type: application/json' -H 'cache-control: no-transform' \
       -d '{ "tags": ["web"] , "q": "rust" }'
HTTP/1.1 200 OK
x-cache: MISS
x-cache-key: e6e607da5d505dac7bd56c7466fbed3de63b5f27449b09b680931d07ab880296
x-computation-count: 2
```

## 仕組み④：Location で"ボディ無し GET"に橋渡しする

<!--
- QUERY のレスポンスが Location: /search/{id} を返す意味
- 以降はボディ無しの単純な GET で同じ結果（GET /search/{id}）
- なぜ嬉しいのか（既存のキャッシュ基盤・CDN に乗せやすい等）
- 図解: QUERY → Location → GET の流れ
-->

CDN等でキャッシュされやすい様に、URLだけでキャッシュできるような仕組みも用意されています。
それがこのLocationにGET の URLを公開する仕組みです。
次回以降はこのGETのURLにリクエストを送ることで、同じ内容がキャッシュされて取得できます。

レスポンス組み立て時に、キャッシュキー先頭から作った ID を `Location: /search/{id}` として返します。

```rust
// Location: 等価な GET リソース。クライアントは以降ボディ無しで GET できる。
headers.insert(
    header::LOCATION,
    HeaderValue::from_str(&format!("/search/{id}")).unwrap(),
);
```

案内された `GET /search/{id}` 側は、ボディを見ずに ID だけでキャッシュを引きます。

```rust
/// GET /search/{id} : QUERY が Location で案内した等価リソース。
async fn handle_get_resource(Path(id): Path<String>, State(state): State<AppState>) -> Response {
    let now = now_unix();
    let store = state.store.lock().unwrap();
    match store.get(&id) {
        Some(entry) => {
            let age = now.saturating_sub(entry.created_at);
            build_response(entry, "HIT", age, &id, "", &state)
        }
        None => (
            StatusCode::NOT_FOUND,
            "no such cached resource; run a QUERY first\n",
        )
            .into_response(),
    }
}
```

最初の QUERY が返した `Location: /search/51268f8e4ac13009` を、今度は**ボディ無しの単純な GET**で叩いてみます。ボディを送っていないのに、同じ結果が `X-Cache: HIT` で返ります。

```console
$ curl -s -i localhost:3000/search/51268f8e4ac13009
HTTP/1.1 200 OK
location: /search/51268f8e4ac13009
x-cache: HIT
x-computation-count: 2
```

ここまで来れば、以降は URL だけでキャッシュできるので、既存の CDN やキャッシュ基盤にそのまま乗せられます。

ここで注意なのがあくまでキャッシュなのでGETのURLは無効化される可能性があります。
その場合クライアント側で QUERYで再度リクエストを送る必要があります。

## このデモで割り切ったこと（誠実に書く）

<!--
- インメモリ単一プロセス／MAX_AGE で stale 再計算／content-encoding 正規化は未実装 など
- 「実運用ではここを考える必要がある」を一言
-->

このデモでは以下のことは考慮してません。
インメモリのキャッシュのため、実際には並行のサーバーとキャッシュをどう共有するか
MAX_AGEで再計算させること
デコードの処理を挟むこと

実際の運用ではここら辺も入れる必要があります。

## まとめ：QUERY のキャッシュはこう説明できる

<!--
- ボディ＋Content-Type でキー化 → 正規化で安定 → no-transform で制御 → Location で GET に橋渡し
- （軽い考察）検索 API の「GET か POST か」問題に QUERY がどう効くか／実際に使えるのはいつ頃か
- 一次ソース（RFC 10008）へのリンク
-->

見てもらったように
ボディを正規化した後に `Content-Type` と合わせてキー化してキャッシュできます。
またLocationでGETで取得するようにできます。

まだインフラとかでサポートされるまで本格的に採用しづらいですが、一度触ってみると面白いです。

[RFC10008](https://www.rfc-editor.org/rfc/rfc10008.html)
