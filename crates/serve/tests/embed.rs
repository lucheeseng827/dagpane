//! The embed door, over a real socket, on a host: a page framed inside another site's, opened
//! with a token that fixes inputs.
//!
//! What it holds, in order: the page is framed by the token's origin and no other, and refused
//! when its request says it is anything else; the socket opens with the token's locks, and a
//! `Set` on a locked input is `Rejected`; a lock to a value one of the app's filters steps aside
//! at is refused when the session opens, whoever minted the token; and nothing here opens
//! without the sign-in door, or with a token of the other kind. And what a page is told of the
//! tables behind it — their names, versions, when they were made — stops at the host's own pages:
//! an embed is told how old its data is and nothing of what it is called.
//!
//! Keys are generated per test. This repository does not commit them.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use dagpane_auth::{Access, Algorithm, EmbedPolicy, Jwks, Policy};
use dagpane_host::{AppId, Budget, Host, MemAppSource};
use dagpane_serve::{Auth, Embed};
use futures_util::{SinkExt, StreamExt};
use jsonwebtoken::{encode, EncodingKey, Header};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

const B64: base64::engine::general_purpose::GeneralPurpose =
    base64::engine::general_purpose::URL_SAFE_NO_PAD;

const ORIGIN: &str = "https://customer.example";

/// Rows by region, kept to the viewer's own by a filter on `region` — which steps aside at
/// `"all"`, so no lock may be to `"all"`.
const MANIFEST: &str = r#"
[app]
title = "Shop"

[[source]]
name = "sales"
csv = "sales.csv"

[[input]]
name = "region"
select = { options = ["all", "north", "south"], default = "north" }

[[input]]
name = "floor"
number = { min = 0.0, max = 100.0, default = 0.0 }

[[cell]]
name = "mine"
from = "sales"
[[cell.step]]
filter = { column = "region", op = "eq", param = "region", skip_when = "all" }

[[cell]]
name = "total"
from = "mine"
[[cell.step]]
group_by = { agg = [{ column = "amount", agg = "sum", as = "t" }] }
[[cell.step]]
scalar = { column = "t" }

[[cell]]
name = "shown_floor"
from = "floor"

[[pane]]
id = "total"
cell = "total"
metric = { label = "Total" }

[[pane]]
id = "floor"
cell = "shown_floor"
metric = { label = "Floor" }
"#;

/// A throwaway P-256 key: an identity provider's, or the minting service's.
struct Key {
    pkcs8: Vec<u8>,
    jwks: String,
}

impl Key {
    fn new() -> Key {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let point = pair.public_key().as_ref().to_vec();
        Key {
            pkcs8: pkcs8.as_ref().to_vec(),
            jwks: format!(
                r#"{{"keys":[{{"kty":"EC","crv":"P-256","use":"sig","kid":"k1","x":"{}","y":"{}"}}]}}"#,
                B64.encode(&point[1..33]),
                B64.encode(&point[33..65])
            ),
        }
    }

    fn sign(&self, claims: serde_json::Value) -> String {
        let mut header = Header::new(jsonwebtoken::Algorithm::ES256);
        header.kid = Some("k1".into());
        encode(&header, &claims, &EncodingKey::from_ec_der(&self.pkcs8)).unwrap()
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// An embed token for `app` from `ORIGIN`, locking `region` to `value`.
fn embed_token(minter: &Key, app: &str, value: &str) -> String {
    minter.sign(serde_json::json!({
        "sub": "user-42",
        "iss": "https://control.test",
        "aud": "dagpane-embed",
        "exp": now() + 300,
        "app": app,
        "origin": ORIGIN,
        "lock": { "region": { "kind": "text", "v": value } },
    }))
}

/// A host serving `shop.test`, behind a sign-in door with `idp`'s keys and — given a minter —
/// an embed door with its keys.
async fn start(idp: &Key, minter: Option<&Key>) -> (tempfile::TempDir, SocketAddr) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("sales.csv"),
        "region,amount\nnorth,10\nsouth,20\nnorth,5\n",
    )
    .unwrap();
    serve(dir, MANIFEST, idp, minter).await
}

/// [`start`], serving `manifest` over what `dir` holds.
async fn serve(
    dir: tempfile::TempDir,
    manifest: &str,
    idp: &Key,
    minter: Option<&Key>,
) -> (tempfile::TempDir, SocketAddr) {
    let source = Arc::new(MemAppSource::new());
    source.publish(
        "shop.test",
        &AppId::parse("shop").unwrap(),
        manifest.to_string(),
        dir.path(),
    );
    let host = Arc::new(Host::new(
        source,
        Budget::new(64 << 20, Duration::from_secs(3600)),
    ));
    let auth = Arc::new(Auth {
        jwks: Jwks::parse(&idp.jwks).unwrap(),
        policy: Policy {
            issuer: "https://idp.test".into(),
            audience: "dagpane".into(),
            algorithms: BTreeSet::from([Algorithm::ES256]),
            leeway_seconds: 5,
            access: Access::AnyApp,
        },
        login: None,
        embed: minter.map(|minter| Embed {
            jwks: Jwks::parse(&minter.jwks).unwrap(),
            policy: EmbedPolicy {
                issuer: "https://control.test".into(),
                audience: "dagpane-embed".into(),
                algorithms: BTreeSet::from([Algorithm::ES256]),
                leeway_seconds: 5,
                max_lifetime_seconds: 900,
            },
        }),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = dagpane_serve::serve_host_on_with(host, listener, Some(auth)).await;
    });
    for _ in 0..200 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            return (dir, addr);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the host never began accepting");
}

/// A GET of `shop.test`'s page with `headers`: its status, and its whole response.
async fn page(addr: SocketAddr, query: &str, headers: &[(&str, &str)]) -> (u16, String) {
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let extra: String = headers
        .iter()
        .map(|(k, v)| format!("{k}: {v}\r\n"))
        .collect();
    stream
        .write_all(
            format!("GET /{query} HTTP/1.1\r\nhost: shop.test\r\n{extra}connection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response).await;
    let status = response
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, response)
}

/// A response's header, by name, case-insensitively.
fn header<'a>(response: &'a str, name: &str) -> Option<&'a str> {
    response.split("\r\n\r\n").next()?.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

type Socket = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

/// The socket of `shop.test`, offering `protocols`: the opening frame, or the status refused.
async fn open(addr: SocketAddr, protocols: &str) -> Result<(Socket, serde_json::Value), u16> {
    let mut request = "ws://shop.test/ws".into_client_request().unwrap();
    request
        .headers_mut()
        .insert("sec-websocket-protocol", protocols.parse().unwrap());
    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut socket = match tokio_tungstenite::client_async(request, stream).await {
        Ok((socket, _)) => socket,
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            return Err(response.status().as_u16())
        }
        Err(e) => panic!("the upgrade failed for another reason: {e}"),
    };
    let init = next(&mut socket).await;
    assert_eq!(init["type"], "init", "{init}");
    Ok((socket, init))
}

async fn next(socket: &mut Socket) -> serde_json::Value {
    loop {
        match socket.next().await.unwrap().unwrap() {
            Message::Text(text) => return serde_json::from_str(&text).unwrap(),
            Message::Close(frame) => panic!("closed: {frame:?}"),
            _ => continue,
        }
    }
}

/// A metric pane's shown value in an opening frame's `views` or a later frame's `panes`.
fn shown(frame: &serde_json::Value, pane: &str) -> Option<String> {
    ["views", "panes"]
        .iter()
        .filter_map(|field| frame[*field].as_array())
        .flatten()
        .find(|u| u["id"] == pane && u.get("view").is_some())
        .and_then(|u| u["view"]["value"].as_str().map(str::to_string))
}

#[tokio::test(flavor = "multi_thread")]
async fn an_embed_page_is_framed_by_its_tokens_origin_alone_and_refused_off_it() {
    let (idp, minter) = (Key::new(), Key::new());
    let (_dir, addr) = start(&idp, Some(&minter)).await;
    let query = format!("?embed={}", embed_token(&minter, "shop.test", "south"));
    let framed = [
        ("sec-fetch-dest", "iframe"),
        ("referer", "https://customer.example/orders"),
    ];

    let (status, response) = page(addr, &query, &framed).await;
    assert_eq!(status, 200, "{response}");
    assert_eq!(
        header(&response, "content-security-policy"),
        Some("frame-ancestors https://customer.example")
    );
    assert_eq!(header(&response, "referrer-policy"), Some("no-referrer"));
    assert_eq!(header(&response, "cache-control"), Some("no-store"));
    // With no `Referer` at all — a page can ask for none — it is still served, framed to the
    // token's origin, and the browser holds that.
    let (status, _) = page(addr, &query, &[("sec-fetch-dest", "iframe")]).await;
    assert_eq!(status, 200);

    // Off its origin: another site's page framing it, or the page opened at the top level.
    let elsewhere = [
        ("sec-fetch-dest", "iframe"),
        ("referer", "https://evil.example/"),
    ];
    let (status, response) = page(addr, &query, &elsewhere).await;
    assert_eq!(status, 403, "{response}");
    assert!(response.contains("only inside a frame on the site it was made for"));
    let top = [
        ("sec-fetch-dest", "document"),
        ("referer", "https://customer.example/"),
    ];
    assert_eq!(page(addr, &query, &top).await.0, 403);

    // A page opened without an embed token is framed by its own origin and no other.
    let (status, response) = page(addr, "", &[]).await;
    assert_eq!(status, 200);
    assert_eq!(
        header(&response, "content-security-policy"),
        Some("frame-ancestors 'self'")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_set_on_a_locked_input_is_rejected_and_the_holder_sees_their_rows_only() {
    let (idp, minter) = (Key::new(), Key::new());
    let (_dir, addr) = start(&idp, Some(&minter)).await;
    let token = embed_token(&minter, "shop.test", "south");

    let (mut socket, init) = open(addr, &format!("dagpane, dagpane.embed.{token}"))
        .await
        .expect("an embed token from the minter opens its app");
    assert_eq!(
        init["locked"],
        serde_json::json!({ "region": { "kind": "text", "v": "south" } })
    );
    let south = shown(&init, "total");
    assert_eq!(south.as_deref(), Some("20"), "{init}");

    // A Set naming the locked input is refused whole: the other value in it does not move.
    socket
        .send(Message::Text(
            serde_json::json!({ "type": "set", "seq": 1, "values": {
                "region": { "kind": "text", "v": "all" },
                "floor": { "kind": "float", "v": 7.0 },
            }})
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let refused = next(&mut socket).await;
    assert_eq!(refused["type"], "rejected", "{refused}");
    assert_eq!(refused["seq"], 1);
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("`region` is locked"),
        "{refused}"
    );

    // A Set on any other input is the session's as ever, over the locked rows.
    socket
        .send(Message::Text(
            serde_json::json!({ "type": "set", "seq": 2, "values": {
                "floor": { "kind": "float", "v": 7.0 },
            }})
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let patch = next(&mut socket).await;
    assert_eq!(patch["type"], "patch", "{patch}");
    assert_eq!(shown(&patch, "floor").as_deref(), Some("7"), "{patch}");
    assert_eq!(shown(&patch, "total"), None, "the locked rows did not move");

    // A resumed value for the locked input is dropped, and the lock holds.
    let resumed = r#"{"region":{"kind":"text","v":"north"}}"#;
    let mut request = format!("ws://shop.test/ws?s={}", urlencode(resumed))
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "sec-websocket-protocol",
        format!("dagpane, dagpane.embed.{token}").parse().unwrap(),
    );
    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let (mut again, _) = tokio_tungstenite::client_async(request, stream)
        .await
        .unwrap();
    let init = next(&mut again).await;
    assert_eq!(shown(&init, "total").as_deref(), Some("20"), "{init}");
    assert_eq!(init["dropped"][0]["input"], "region", "{init}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lock_to_a_value_a_filter_steps_aside_at_is_refused_when_the_session_opens() {
    let (idp, minter) = (Key::new(), Key::new());
    let (_dir, addr) = start(&idp, Some(&minter)).await;
    // Minted by something that did not ask `embed::admits` first: the host asks.
    let all = embed_token(&minter, "shop.test", "all");
    assert_eq!(
        open(addr, &format!("dagpane, dagpane.embed.{all}"))
            .await
            .err(),
        Some(403)
    );
    let framed = [
        ("sec-fetch-dest", "iframe"),
        ("referer", "https://customer.example/"),
    ];
    assert_eq!(page(addr, &format!("?embed={all}"), &framed).await.0, 403);
    // And a value its control could never have produced.
    let nowhere = embed_token(&minter, "shop.test", "nowhere");
    assert_eq!(
        open(addr, &format!("dagpane, dagpane.embed.{nowhere}"))
            .await
            .err(),
        Some(403)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_embed_token_opens_only_its_app_and_only_where_embeds_are_taken() {
    let (idp, minter) = (Key::new(), Key::new());
    let (_dir, addr) = start(&idp, Some(&minter)).await;
    // For an app of the same label at another name: the whole host name is what a token opens,
    // so one tenant's `shop` never opens another's.
    let namesake = embed_token(&minter, "shop.elsewhere.test", "south");
    assert_eq!(
        open(addr, &format!("dagpane, dagpane.embed.{namesake}"))
            .await
            .err(),
        Some(403)
    );
    // For another app.
    let other = embed_token(&minter, "ops.test", "south");
    assert_eq!(
        open(addr, &format!("dagpane, dagpane.embed.{other}"))
            .await
            .err(),
        Some(403)
    );
    // Signed by the identity provider rather than the minter: not an embed token here.
    let forged = embed_token(&idp, "shop.test", "south");
    assert_eq!(
        open(addr, &format!("dagpane, dagpane.embed.{forged}"))
            .await
            .err(),
        Some(401)
    );
    // An embed token in the sign-in subprotocol is not a sign-in token either.
    let token = embed_token(&minter, "shop.test", "south");
    assert_eq!(
        open(addr, &format!("dagpane, dagpane.auth.{token}"))
            .await
            .err(),
        Some(401)
    );

    // A host with no embed door takes no embed token at all.
    let (_dir, bare) = start(&idp, None).await;
    assert_eq!(
        open(bare, &format!("dagpane, dagpane.embed.{token}"))
            .await
            .err(),
        Some(401)
    );
    let framed = [
        ("sec-fetch-dest", "iframe"),
        ("referer", "https://customer.example/"),
    ];
    assert_eq!(page(bare, &format!("?embed={token}"), &framed).await.0, 401);
}

/// `sales.parquet` as Lakeleto writes a mart's version: these amounts, north and south, and the
/// mart's name and `version` in the footer.
fn write_mart(dir: &std::path::Path, version: &str, amounts: [i64; 3]) {
    use arrow_array::{ArrayRef, Int64Array, RecordBatch, StringArray};
    use parquet::arrow::ArrowWriter;
    use parquet::file::metadata::KeyValue;
    use parquet::file::properties::WriterProperties;

    let batch = RecordBatch::try_from_iter([
        (
            "region",
            Arc::new(StringArray::from(vec!["north", "south", "north"])) as ArrayRef,
        ),
        ("amount", Arc::new(Int64Array::from(amounts.to_vec()))),
    ])
    .unwrap();
    let provenance = format!(
        r#"{{"provenance_version":1,"name":"marts/sales/{version}","created_at_ms":1795996800000,"rows":3}}"#
    );
    let props = WriterProperties::builder()
        .set_key_value_metadata(Some(vec![KeyValue::new(
            "lakeleto.provenance".to_string(),
            provenance,
        )]))
        .build();
    let mut out = Vec::new();
    let mut writer = ArrowWriter::try_new(&mut out, batch.schema(), Some(props)).unwrap();
    writer.write(&batch).unwrap();
    writer.close().unwrap();
    // Written aside and renamed, as a promotion lands: a read never finds half a file.
    let aside = dir.join("sales.parquet.tmp");
    std::fs::write(&aside, out).unwrap();
    std::fs::rename(aside, dir.join("sales.parquet")).unwrap();
}

/// Frames from `socket` until `done` says so, or the deadline: every one of them.
async fn until(
    socket: &mut Socket,
    done: impl Fn(&serde_json::Value) -> bool,
) -> Vec<serde_json::Value> {
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let frame = tokio::time::timeout_at(deadline, next(socket))
            .await
            .unwrap_or_else(|_| panic!("the frame waited for never came; had {seen:#?}"));
        let stop = done(&frame);
        seen.push(frame);
        if stop {
            return seen;
        }
    }
}

/// The version a frame's label for `sales` names, wherever the frame carries one.
fn labelled(frame: &serde_json::Value) -> Option<&str> {
    let freshness = match frame["type"].as_str()? {
        "source_status" => frame,
        "init" | "reloaded" => frame["freshness"].as_array()?.first()?,
        _ => return None,
    };
    freshness["label"]["version"].as_str()
}

/// A page on the host is told which version of which table it reads, as each refresh brings
/// one — new rows, or the same rows promoted again — and an embed of the same app, on another
/// site, is told how old its rows are and never what they are called.
#[tokio::test(flavor = "multi_thread")]
async fn an_embed_is_never_told_the_names_of_the_tables_behind_it() {
    let (idp, minter) = (Key::new(), Key::new());
    let dir = tempfile::tempdir().unwrap();
    write_mart(dir.path(), "v20261130T040000Z", [10, 20, 5]);
    let manifest = MANIFEST.replace(
        "csv = \"sales.csv\"",
        "file = { path = \"sales.parquet\" }\nrefresh_secs = 1",
    );
    let (dir, addr) = serve(dir, &manifest, &idp, Some(&minter)).await;

    let signed_in = idp.sign(serde_json::json!({
        "sub": "alice", "iss": "https://idp.test", "aud": "dagpane", "exp": now() + 300,
    }));
    let (mut page, init) = open(addr, &format!("dagpane, dagpane.auth.{signed_in}"))
        .await
        .expect("a signed-in page opens");
    let opened = &init["freshness"][0];
    assert_eq!(opened["label"]["table"], "marts/sales", "{init}");
    assert_eq!(opened["label"]["version"], "v20261130T040000Z", "{init}");
    assert_eq!(
        opened["label"]["made_unix_ms"], 1_795_996_800_000_u64,
        "{init}"
    );

    let token = embed_token(&minter, "shop.test", "south");
    let (mut embed, embed_init) = open(addr, &format!("dagpane, dagpane.embed.{token}"))
        .await
        .expect("an embed opens");
    assert_eq!(
        embed_init["freshness"][0]["state"]["kind"], "ok",
        "an embed is still told where its sources stand: {embed_init}"
    );
    let mut told = vec![embed_init];

    // The same rows promoted as a new version: the page is relabelled, and repainted nowhere.
    write_mart(dir.path(), "v20261201T040000Z", [10, 20, 5]);
    let frames = until(&mut page, |f| labelled(f) == Some("v20261201T040000Z")).await;
    let relabel = frames.last().unwrap();
    assert_eq!(relabel["type"], "source_status", "{frames:#?}");
    assert!(
        frames.iter().all(|f| f["type"] != "reloaded"),
        "{frames:#?}"
    );
    told.extend(until(&mut embed, |f| f["type"] == "source_status").await);

    // New rows under another version: the page's `reloaded` frame names it.
    write_mart(dir.path(), "v20261202T040000Z", [11, 21, 5]);
    let frames = until(&mut page, |f| labelled(f) == Some("v20261202T040000Z")).await;
    assert_eq!(frames.last().unwrap()["type"], "reloaded", "{frames:#?}");
    told.extend(until(&mut embed, |f| f["type"] == "reloaded").await);

    // Everything the embed was told, from its opening frame on: where its sources stand, and
    // nothing of what they are called — not in a freshness, and not anywhere else in a frame.
    for frame in &told {
        let freshness: Vec<&serde_json::Value> = match frame["type"].as_str() {
            Some("source_status") => vec![frame],
            _ => frame["freshness"]
                .as_array()
                .into_iter()
                .flatten()
                .collect(),
        };
        let text = frame.to_string();
        assert!(
            freshness.iter().all(|f| f.get("label").is_none())
                && !text.contains("marts/")
                && !text.contains("v2026"),
            "an embed was told what its tables are called: {text}"
        );
    }
    assert!(told.iter().any(|f| f["type"] == "source_status"));
    let reloaded = told.last().unwrap();
    assert_eq!(
        shown(reloaded, "total").as_deref(),
        Some("21"),
        "{reloaded}"
    );
}

fn urlencode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A metric's raw `number` is for the page's "since you last looked" line, which an embed does
/// not draw — so an embed is sent what it shows and nothing finer, on the opening frame and on
/// every patch, while a signed-in page on the host gets it.
#[tokio::test(flavor = "multi_thread")]
async fn an_embed_is_sent_a_metric_as_it_is_shown_and_not_its_raw_number() {
    let (idp, minter) = (Key::new(), Key::new());
    let (_dir, addr) = start(&idp, Some(&minter)).await;
    let number = |frame: &serde_json::Value, pane: &str| {
        ["views", "panes"]
            .iter()
            .filter_map(|field| frame[*field].as_array())
            .flatten()
            .find(|u| u["id"] == pane)
            .map(|u| u["view"].get("number").cloned())
    };

    let signed_in = idp.sign(serde_json::json!({
        "sub": "alice", "iss": "https://idp.test", "aud": "dagpane", "exp": now() + 300,
    }));
    let (_page, init) = open(addr, &format!("dagpane, dagpane.auth.{signed_in}"))
        .await
        .expect("a signed-in page opens");
    assert!(
        matches!(number(&init, "total"), Some(Some(_))),
        "the host's own page is sent the number: {init}"
    );

    let token = embed_token(&minter, "shop.test", "south");
    let (mut embed, init) = open(addr, &format!("dagpane, dagpane.embed.{token}"))
        .await
        .expect("an embed opens");
    assert_eq!(shown(&init, "total").as_deref(), Some("20"), "{init}");
    assert_eq!(number(&init, "total"), Some(None), "{init}");
    embed
        .send(Message::Text(
            serde_json::json!({ "type": "set", "seq": 1, "values": {
                "floor": { "kind": "float", "v": 7.0 },
            }})
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let patch = next(&mut embed).await;
    assert_eq!(shown(&patch, "floor").as_deref(), Some("7"), "{patch}");
    assert_eq!(number(&patch, "floor"), Some(None), "{patch}");
}

/// A metric's configured `target` is an exact number too, and it rides the opening frame's pane
/// definitions: an embed is told the target only as it is drawn — in the view's `target` — and
/// a signed-in page on the host is told it as configured.
#[tokio::test(flavor = "multi_thread")]
async fn an_embed_is_told_a_target_only_as_it_is_drawn() {
    let (idp, minter) = (Key::new(), Key::new());
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("sales.csv"),
        "region,amount\nnorth,10\nsouth,20\nnorth,5\n",
    )
    .unwrap();
    let manifest = MANIFEST.replace(
        "metric = { label = \"Total\" }",
        "metric = { label = \"Total\", target = 40, better = \"up\" }",
    );
    assert_ne!(
        manifest, MANIFEST,
        "the fixture has the pane this test means"
    );
    let (_dir, addr) = serve(dir, &manifest, &idp, Some(&minter)).await;
    let pane = |init: &serde_json::Value| {
        init["panes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "total")
            .cloned()
            .unwrap()
    };
    let drawn = |init: &serde_json::Value| {
        init["views"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["id"] == "total")
            .map(|u| u["view"]["target"].clone())
            .unwrap()
    };

    let signed_in = idp.sign(serde_json::json!({
        "sub": "alice", "iss": "https://idp.test", "aud": "dagpane", "exp": now() + 300,
    }));
    let (_page, init) = open(addr, &format!("dagpane, dagpane.auth.{signed_in}"))
        .await
        .expect("a signed-in page opens");
    assert_eq!(pane(&init)["target"], 40.0, "{init}");

    let token = embed_token(&minter, "shop.test", "south");
    let (_embed, init) = open(addr, &format!("dagpane, dagpane.embed.{token}"))
        .await
        .expect("an embed opens");
    assert!(pane(&init).get("target").is_none(), "{init}");
    assert_eq!(
        drawn(&init),
        serde_json::json!({ "text": "40", "percent": "50%", "fill": 0.5, "met": false }),
        "{init}"
    );
}
