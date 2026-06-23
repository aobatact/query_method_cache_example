//! RFC 10008 (The HTTP QUERY Method) のキャッシュ戦略を axum で再現するデモ。
//!
//! 再現しているポイント:
//!   1. QUERY メソッド … ボディを持つ安全・冪等なリクエスト。
//!   2. キャッシュキー … GET と違い「リクエストボディ + メタデータ(Content-Type)」から作る。
//!   3. コンテンツ正規化 … `+json` のキー順・空白差を吸収してキーを安定させる。
//!      ただしリクエストに `Cache-Control: no-transform` があれば正規化しない。
//!   4. Location ヘッダ … 等価な GET リソース(/search/{id})を案内し、
//!      以降はボディを送らない単純な GET でキャッシュできるようにする。
//!
//! レスポンスヘッダで挙動を可視化している:
//!   X-Cache            HIT / MISS
//!   X-Cache-Key        正規化後に算出したキャッシュキー(sha256)
//!   X-Computation-Count サーバが「重い検索」を実行した累計回数(キャッシュが効くと増えない)
//!   Cache-Control / Age / Location  RFC が言及するキャッシュ用ヘッダ群

use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// キャッシュの新鮮さ(秒)。これを超えたエントリは stale 扱いで再計算する。
const MAX_AGE: u64 = 30;

#[derive(Clone)]
struct AppState {
    store: Arc<Mutex<HashMap<String, CachedEntry>>>, // resource id -> entry
    computations: Arc<AtomicU64>,
}

#[derive(Clone)]
struct CachedEntry {
    body: Vec<u8>,
    content_type: String,
    created_at: u64, // unix epoch (sec)
}

#[tokio::main]
async fn main() {
    let state = AppState {
        store: Arc::new(Mutex::new(HashMap::new())),
        computations: Arc::new(AtomicU64::new(0)),
    };

    let app = Router::new()
        .route("/", get(help))
        // QUERY /search : ボディ付き検索。POST も同じ挙動にして QUERY 非対応ツールでも試せるようにする。
        .route("/search", any(handle_query))
        // GET /search/{id} : QUERY が Location で案内した等価リソース。ボディ無しでキャッシュ可。
        .route("/search/{id}", get(handle_get_resource))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000")
        .await
        .unwrap();
    println!("listening on http://127.0.0.1:3000  (RFC 10008 QUERY cache demo)");
    axum::serve(listener, app).await.unwrap();
}

async fn help() -> Response {
    let text = "\
RFC 10008 QUERY method cache demo

  QUERY /search        body にクエリ(JSON)を入れて検索。レスポンスは正規化済みキーでキャッシュされる。
  GET   /search/{id}   QUERY が返した Location を GET すると、ボディ無しで同じ結果を取得できる。

例(curl は -X QUERY が使える):
  curl -i -X QUERY localhost:3000/search \\
       -H 'content-type: application/json' \\
       -d '{\"q\":\"rust\",\"tags\":[\"web\"]}'

  # キー順・空白を変えても X-Cache: HIT / 同じ X-Cache-Key になる(正規化)
  curl -i -X QUERY localhost:3000/search \\
       -H 'content-type: application/json' \\
       -d '{ \"tags\": [\"web\"] , \"q\": \"rust\" }'

  # no-transform を付けると正規化されず別キー = MISS になる
  curl -i -X QUERY localhost:3000/search \\
       -H 'content-type: application/json' -H 'cache-control: no-transform' \\
       -d '{ \"tags\": [\"web\"] , \"q\": \"rust\" }'
";
    (StatusCode::OK, text).into_response()
}

/// QUERY /search の本体。
async fn handle_query(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // RFC 10008 は QUERY 用。デモの都合で POST も受け付ける。
    if method.as_str() != "QUERY" && method != Method::POST {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "QUERY, POST")],
            "Use the QUERY method on /search\n",
        )
            .into_response();
    }

    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();

    // §2.7: cache key は content + metadata から作る。正規化はキー生成のためだけで本文は変えない。
    // no-transform 指定があれば正規化しない。
    let allow_transform = !request_has_no_transform(&headers);
    let normalized = normalize(&content_type, &body, allow_transform);
    let key = cache_key(&content_type, &normalized);
    let id = key[..16].to_string(); // Location 用の短い等価リソース ID

    let now = now_unix();

    // --- キャッシュ参照 ---
    {
        let store = state.store.lock().unwrap();
        if let Some(entry) = store.get(&id) {
            let age = now.saturating_sub(entry.created_at);
            if age <= MAX_AGE {
                return build_response(entry, "HIT", age, &id, &key, &state);
            }
            // stale: 抜けて再計算へ
        }
    }

    // --- キャッシュミス: 重い検索を実行 ---
    tokio::time::sleep(Duration::from_millis(300)).await; // 計算コストの模擬
    let count = state.computations.fetch_add(1, Ordering::SeqCst) + 1;

    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let results = run_query(&parsed);
    let out = serde_json::to_vec_pretty(&json!({
        "computation_number": count,
        "query": parsed,
        "results": results,
    }))
    .unwrap();

    let entry = CachedEntry {
        body: out,
        content_type: "application/json".to_string(),
        created_at: now,
    };
    state.store.lock().unwrap().insert(id.clone(), entry.clone());

    build_response(&entry, "MISS", 0, &id, &key, &state)
}

/// GET /search/{id} : QUERY が Location で案内した等価リソース。
async fn handle_get_resource(Path(id): Path<String>, State(state): State<AppState>) -> Response {
    let now = now_unix();
    let store = state.store.lock().unwrap();
    match store.get(&id) {
        Some(entry) => {
            let age = now.saturating_sub(entry.created_at);
            // 等価リソースの GET。X-Cache-Key は持たないが Age/Cache-Control は付ける。
            build_response(entry, "HIT", age, &id, "", &state)
        }
        None => (
            StatusCode::NOT_FOUND,
            "no such cached resource; run a QUERY first\n",
        )
            .into_response(),
    }
}

/// キャッシュエントリからレスポンスを組み立て、可視化用ヘッダを付ける。
fn build_response(
    entry: &CachedEntry,
    cache_status: &str,
    age: u64,
    id: &str,
    key: &str,
    state: &AppState,
) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&entry.content_type).unwrap(),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_str(&format!("max-age={MAX_AGE}")).unwrap(),
    );
    headers.insert(header::AGE, HeaderValue::from(age));
    // Location: 等価な GET リソース。クライアントは以降ボディ無しで GET できる。
    headers.insert(
        header::LOCATION,
        HeaderValue::from_str(&format!("/search/{id}")).unwrap(),
    );
    headers.insert("x-cache", HeaderValue::from_str(cache_status).unwrap());
    if !key.is_empty() {
        headers.insert("x-cache-key", HeaderValue::from_str(key).unwrap());
    }
    headers.insert(
        "x-computation-count",
        HeaderValue::from(state.computations.load(Ordering::SeqCst)),
    );

    (StatusCode::OK, headers, entry.body.clone()).into_response()
}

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

/// application/json も application/foo+json も JSON 扱い("+json" suffix ルール)。
fn is_json(content_type: &str) -> bool {
    media_type_base(content_type).contains("json")
}

fn request_has_no_transform(headers: &HeaderMap) -> bool {
    headers
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_ascii_lowercase().contains("no-transform"))
        .unwrap_or(false)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// 「重い検索」の中身。小さなデータセットを q(部分一致) と tags で絞り込む。
fn run_query(query: &Value) -> Value {
    const DATASET: &[(&str, &[&str])] = &[
        ("axum web framework", &["web", "rust"]),
        ("tokio async runtime", &["async", "rust"]),
        ("serde json serialization", &["json", "rust"]),
        ("react frontend", &["web", "js"]),
        ("postgres database", &["db"]),
    ];

    let q = query.get("q").and_then(Value::as_str).unwrap_or("");
    let want_tags: Vec<&str> = query
        .get("tags")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let hits: Vec<Value> = DATASET
        .iter()
        .filter(|(title, tags)| {
            let q_ok = q.is_empty() || title.contains(q);
            let tags_ok = want_tags.iter().all(|t| tags.contains(t));
            q_ok && tags_ok
        })
        .map(|(title, tags)| json!({ "title": title, "tags": tags }))
        .collect();

    json!(hits)
}
