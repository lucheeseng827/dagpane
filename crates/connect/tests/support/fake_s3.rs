//! A stand-in for S3 on localhost, for the bucket source's tests: one bucket, `lake`, served
//! path-style from objects in memory — `ListObjectsV2` (two keys a page unless told otherwise,
//! so every listing of more pages through its continuation tokens), `HEAD`, `GET` with `Range`,
//! `If-Match` and `If-None-Match`, `PUT` with `If-Match` and `If-None-Match: *`, and `DELETE`.
//! It logs every request and counts the object bytes it sends.
//!
//! Included by each test binary that needs it: `#[path = "support/fake_s3.rs"] mod fake_s3;`.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub const BUCKET: &str = "lake";
const PAGE: usize = 2;

/// Whose protocol the stand-in speaks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Dialect {
    #[default]
    S3,
    Google,
    /// The account is `acmelake`, and in the path.
    Azure,
}

/// A request as it arrived.
#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    pub target: String,
    pub authorization: Option<String>,
    pub range: Option<String>,
    pub if_match: Option<String>,
    pub if_none_match: Option<String>,
    pub content_type: Option<String>,
    /// `x-amz-content-sha256`: the hash a signed request says its body has.
    pub content_sha256: Option<String>,
    pub security_token: Option<String>,
    /// `x-goog-if-generation-match`, Google's.
    pub if_generation: Option<String>,
    /// `x-ms-blob-type` and `x-ms-version`, Azure's.
    pub blob_type: Option<String>,
    pub ms_version: Option<String>,
    pub body: Vec<u8>,
}

#[derive(Clone)]
struct Stored {
    body: Arc<Vec<u8>>,
    etag: String,
    /// Google's: one for each write, whatever the ETag says.
    generation: u64,
    /// Seconds after 2026-11-14T00:00:00Z.
    modified: u64,
    /// Milliseconds into that second: a listing says them, a `HEAD` does not.
    millis: u32,
}

#[derive(Default)]
struct State {
    dialect: Dialect,
    objects: Mutex<BTreeMap<String, Stored>>,
    requests: Mutex<Vec<Seen>>,
    sent: AtomicU64,
    clock: AtomicU64,
    versions: AtomicU64,
    /// Replace this object, with these bytes, when the next `GET` of it arrives.
    swap: Mutex<Option<(String, Vec<u8>)>>,
    /// Answer every request for an object with this status and error message.
    refusal: Mutex<Option<(u16, String, String)>>,
    /// Answer a request for an object that is not there with `403`.
    hides_absence: std::sync::atomic::AtomicBool,
    /// Send `HEAD`s with neither `ETag` nor `Last-Modified`.
    bare_heads: std::sync::atomic::AtomicBool,
    /// Keys a listing page names; [`PAGE`] when 0.
    page: AtomicUsize,
    /// Answer the next listing that a token continues with `200` and this instead of a page.
    not_a_page: Mutex<Option<String>>,
    /// Write these, and delete the ones with no bytes, when a token next continues a listing.
    published: Mutex<Vec<(String, Option<Vec<u8>>)>>,
    /// Answer a conditional `PUT` with this status and error body, storing nothing.
    no_conditions: Mutex<Option<(u16, String)>>,
    /// Answer the next `PUT` with this status.
    refuse_put: Mutex<Option<u16>>,
    /// How long each `GET` of an object takes, and the most that were under way at once.
    get_millis: AtomicU64,
    getting: AtomicUsize,
    most_getting: AtomicUsize,
}

impl State {
    fn put(&self, key: &str, body: Vec<u8>) {
        let at = self.clock.fetch_add(1, Ordering::Relaxed) + 1;
        self.put_at(key, body, at);
    }

    fn put_at(&self, key: &str, body: Vec<u8>, at: u64) {
        let n = self.versions.fetch_add(1, Ordering::Relaxed);
        self.clock.fetch_max(at, Ordering::Relaxed);
        self.objects.lock().unwrap().insert(
            key.to_string(),
            Stored {
                body: Arc::new(body),
                etag: format!("\"etag-{n}\""),
                generation: n + 1,
                modified: at,
                millis: 0,
            },
        );
    }
}

pub struct FakeS3 {
    addr: SocketAddr,
    state: Arc<State>,
}

impl FakeS3 {
    pub fn start() -> FakeS3 {
        FakeS3::speaking(Dialect::S3)
    }

    /// The same store as another cloud's: Google's writes are conditional on a generation, and
    /// Azure's listing and paths are its own.
    pub fn speaking(dialect: Dialect) -> FakeS3 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(State {
            dialect,
            ..State::default()
        });
        let shared = Arc::clone(&state);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let state = Arc::clone(&shared);
                std::thread::spawn(move || serve(stream, &state));
            }
        });
        FakeS3 { addr, state }
    }

    /// `http://127.0.0.1:<port>`, for `with_endpoint`.
    pub fn endpoint(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Write `key`, a second after the last write.
    pub fn put(&self, key: &str, body: impl Into<Vec<u8>>) {
        self.state.put(key, body.into());
    }

    /// Write `key` as modified `at` seconds and `millis` milliseconds after the fake's epoch.
    pub fn put_at_millis(&self, key: &str, body: impl Into<Vec<u8>>, at: u64, millis: u32) {
        self.put_at(key, body, at);
        if let Some(o) = self.state.objects.lock().unwrap().get_mut(key) {
            o.millis = millis;
        }
    }

    /// Write `key` as modified `at` seconds after the fake's epoch.
    pub fn put_at(&self, key: &str, body: impl Into<Vec<u8>>, at: u64) {
        self.state.put_at(key, body.into(), at);
    }

    /// Write `key` as a store that gives no ETag does.
    pub fn put_untagged(&self, key: &str, body: impl Into<Vec<u8>>) {
        self.put(key, body);
        if let Some(o) = self.state.objects.lock().unwrap().get_mut(key) {
            o.etag = String::new();
        }
    }

    /// Write `key` as a store whose ETag says nothing of the content does.
    pub fn put_tagged(&self, key: &str, body: impl Into<Vec<u8>>, etag: &str) {
        self.put(key, body);
        if let Some(o) = self.state.objects.lock().unwrap().get_mut(key) {
            o.etag = etag.to_string();
        }
    }

    /// Answer every request for an object with `status` and an S3 error whose message is
    /// `message`.
    pub fn refuse(&self, status: u16, message: &str) {
        self.refuse_as(status, "AccessDenied", message);
    }

    /// [`FakeS3::refuse`], under a code of its own: `403` is also what a bad key is.
    pub fn refuse_as(&self, status: u16, code: &str, message: &str) {
        *self.state.refusal.lock().unwrap() = Some((status, code.to_string(), message.to_string()));
    }

    /// Answer for an object that is not there as S3 does to a role that may read objects and not
    /// list them: without saying so.
    pub fn hide_absence(&self) {
        self.state.hides_absence.store(true, Ordering::Relaxed);
    }

    /// Answer `HEAD`s with neither validator, as a store that sends none does.
    pub fn bare_heads(&self) {
        self.state.bare_heads.store(true, Ordering::Relaxed);
    }

    pub fn delete(&self, key: &str) {
        self.state.objects.lock().unwrap().remove(key);
    }

    /// List `keys` to a page, so that a prefix of fewer is listed by one request, as S3 lists one
    /// of up to a thousand.
    pub fn page(&self, keys: usize) {
        self.state.page.store(keys, Ordering::Relaxed);
    }

    /// Answer the next listing that a token continues with `200` and `body`, which is no page.
    pub fn break_next_continuation(&self, body: &str) {
        *self.state.not_a_page.lock().unwrap() = Some(body.to_string());
    }

    /// Write each of `objects`, and delete the ones with no bytes, between the first page of the
    /// next listing and its second.
    pub fn publish_between_pages(&self, objects: &[(&str, Option<&str>)]) {
        *self.state.published.lock().unwrap() = objects
            .iter()
            .map(|(key, body)| (key.to_string(), body.map(|b| b.as_bytes().to_vec())))
            .collect();
    }

    /// Answer every conditional `PUT` with `status` and an error of `code`, as a store that does
    /// not do them does.
    pub fn no_conditional_writes(&self, status: u16, code: &str) {
        let body = format!("<Error><Code>{code}</Code><Message>A header you provided implies functionality</Message></Error>");
        *self.state.no_conditions.lock().unwrap() = Some((status, body));
    }

    /// Answer the next `PUT` with `status`, storing nothing.
    pub fn refuse_next_put(&self, status: u16) {
        *self.state.refuse_put.lock().unwrap() = Some(status);
    }

    /// Take `millis` over every `GET` of an object.
    pub fn slow_gets(&self, millis: u64) {
        self.state.get_millis.store(millis, Ordering::Relaxed);
    }

    /// The most `GET`s of objects that were being answered at one time.
    pub fn most_gets_at_once(&self) -> usize {
        self.state.most_getting.load(Ordering::Relaxed)
    }

    /// `key`'s bytes and ETag, when it is there.
    pub fn stored(&self, key: &str) -> Option<(Vec<u8>, String)> {
        let objects = self.state.objects.lock().unwrap();
        objects.get(key).map(|o| (o.body.to_vec(), o.etag.clone()))
    }

    /// How many requests were listings, and how many read an object's bytes.
    pub fn lists_and_gets(&self) -> (usize, usize) {
        let requests = self.requests();
        let listing = |r: &&Seen| r.target.contains("list-type=2");
        let lists = requests.iter().filter(listing).count();
        let gets = requests.iter().filter(|r| r.method == "GET").count();
        (lists, gets - lists)
    }

    /// Replace `key` with `body` just before the next `GET` of it is answered.
    pub fn swap_on_next_get(&self, key: &str, body: impl Into<Vec<u8>>) {
        *self.state.swap.lock().unwrap() = Some((key.to_string(), body.into()));
    }

    /// Object bytes sent so far, by `GET`.
    pub fn sent(&self) -> u64 {
        self.state.sent.load(Ordering::Relaxed)
    }

    pub fn requests(&self) -> Vec<Seen> {
        self.state.requests.lock().unwrap().clone()
    }

    pub fn clear_requests(&self) {
        self.state.requests.lock().unwrap().clear();
    }
}

fn time(at: u64, millis: u32) -> String {
    format!(
        "2026-11-14T{:02}:{:02}:{:02}.{millis:03}Z",
        at / 3600 % 24,
        at / 60 % 60,
        at % 60
    )
}

/// As a `HEAD` sends it, the way S3 does: an HTTP date. 2026-11-14 was a Saturday.
fn http_time(at: u64) -> String {
    format!(
        "Sat, 14 Nov 2026 {:02}:{:02}:{:02} GMT",
        at / 3600 % 24,
        at / 60 % 60,
        at % 60
    )
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn serve(stream: TcpStream, state: &State) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let mut seen = Seen {
        method: method.clone(),
        target: target.clone(),
        authorization: None,
        range: None,
        if_match: None,
        if_none_match: None,
        content_type: None,
        content_sha256: None,
        security_token: None,
        if_generation: None,
        blob_type: None,
        ms_version: None,
        body: Vec::new(),
    };
    let mut length = 0;
    loop {
        let mut h = String::new();
        match reader.read_line(&mut h) {
            Ok(0) | Err(_) => break,
            Ok(_) if h == "\r\n" || h == "\n" => break,
            Ok(_) => {
                if let Some((name, value)) = h.split_once(':') {
                    let value = value.trim();
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.parse().unwrap();
                    }
                    let value = Some(value.to_string());
                    match name.to_ascii_lowercase().as_str() {
                        "authorization" => seen.authorization = value,
                        "range" => seen.range = value,
                        "if-match" => seen.if_match = value,
                        "if-none-match" => seen.if_none_match = value,
                        "content-type" => seen.content_type = value,
                        "x-goog-if-generation-match" => seen.if_generation = value,
                        "x-ms-blob-type" => seen.blob_type = value,
                        "x-ms-version" => seen.ms_version = value,
                        "x-amz-content-sha256" => seen.content_sha256 = value,
                        "x-amz-security-token" => seen.security_token = value,
                        _ => {}
                    }
                }
            }
        }
    }
    seen.body = vec![0; length];
    if reader.read_exact(&mut seen.body).is_err() {
        return;
    }
    state.requests.lock().unwrap().push(seen.clone());

    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let params: BTreeMap<String, String> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect();
    let rest = path
        .strip_prefix(match state.dialect {
            Dialect::Azure => "/acmelake",
            _ => "",
        })
        .and_then(|path| path.strip_prefix(&format!("/{BUCKET}")))
        .map(|r| r.strip_prefix('/').unwrap_or(r));
    let mut out = stream;
    let Some(key) = rest else {
        return respond(
            &mut out,
            404,
            &[],
            b"<Error><Code>NoSuchBucket</Code></Error>",
            true,
        );
    };
    if state.dialect == Dialect::Azure && seen.ms_version.is_none() {
        let body = b"<Error><Code>MissingRequiredHeader</Code></Error>";
        return respond(&mut out, 400, &[], body, true);
    }
    if key.is_empty() {
        return match state.dialect {
            Dialect::Azure => list_as_azure(&mut out, state, &params),
            _ => list(&mut out, state, &params),
        };
    }
    let key = decode(key);
    if let Some((status, code, message)) = state.refusal.lock().unwrap().clone() {
        let body = format!("<Error><Code>{code}</Code><Message>{message}</Message></Error>");
        return respond(&mut out, status, &[], body.as_bytes(), method != "HEAD");
    }

    if method == "PUT" {
        return put(&mut out, state, &key, &seen);
    }
    if method == "DELETE" {
        // S3 answers one that is not there the same way.
        state.objects.lock().unwrap().remove(&key);
        return respond(&mut out, 204, &[], b"", false);
    }

    if method == "GET" {
        wait_as_a_get(state);
        let swap = {
            let mut swap = state.swap.lock().unwrap();
            match &*swap {
                Some((k, _)) if *k == key => swap.take(),
                _ => None,
            }
        };
        if let Some((k, body)) = swap {
            let n = state.versions.fetch_add(1, Ordering::Relaxed);
            let at = state.clock.fetch_add(1, Ordering::Relaxed) + 1;
            state.objects.lock().unwrap().insert(
                k,
                Stored {
                    body: Arc::new(body),
                    etag: format!("\"etag-{n}\""),
                    generation: n + 1,
                    modified: at,
                    millis: 0,
                },
            );
        }
    }
    let Some(object) = state.objects.lock().unwrap().get(&key).cloned() else {
        if state.hides_absence.load(Ordering::Relaxed) {
            let body = b"<Error><Code>AccessDenied</Code><Message>Access Denied</Message></Error>";
            return respond(&mut out, 403, &[], body, method != "HEAD");
        }
        let body = format!("<Error><Code>NoSuchKey</Code><Message>The specified key does not exist.</Message><Key>{key}</Key></Error>");
        return respond(&mut out, 404, &[], body.as_bytes(), method != "HEAD");
    };
    if let Some(m) = &seen.if_match {
        if object.etag.is_empty() || *m != object.etag {
            return respond(
                &mut out,
                412,
                &[],
                b"<Error><Code>PreconditionFailed</Code><Message>At least one of the pre-conditions you specified did not hold</Message></Error>",
                true,
            );
        }
    }
    if method == "GET" && !object.etag.is_empty() && seen.if_none_match == Some(object.etag.clone())
    {
        return respond(&mut out, 304, &[("etag", object.etag)], b"", false);
    }
    let mut headers = vec![("last-modified", http_time(object.modified))];
    if !object.etag.is_empty() {
        headers.push(("etag", object.etag.clone()));
        if state.dialect == Dialect::Google {
            headers.push(("x-goog-generation", object.generation.to_string()));
        }
    }
    if method == "HEAD" {
        let mut h = if state.bare_heads.load(Ordering::Relaxed) {
            Vec::new()
        } else {
            headers.clone()
        };
        h.push(("content-length", object.body.len().to_string()));
        let _ = write!(out, "HTTP/1.1 200 OK\r\n");
        for (n, v) in &h {
            let _ = write!(out, "{n}: {v}\r\n");
        }
        let _ = write!(out, "connection: close\r\n\r\n");
        return;
    }
    match seen.range.as_deref().and_then(|r| r.strip_prefix("bytes=")) {
        Some(r) => {
            let (a, b) = r.split_once('-').unwrap();
            let a: usize = a.parse().unwrap();
            let b: usize = b.parse::<usize>().unwrap().min(object.body.len() - 1);
            let slice = &object.body[a..=b];
            state.sent.fetch_add(slice.len() as u64, Ordering::Relaxed);
            respond(&mut out, 206, &headers, slice, true)
        }
        None => {
            state
                .sent
                .fetch_add(object.body.len() as u64, Ordering::Relaxed);
            respond(&mut out, 200, &headers, &object.body, true)
        }
    }
}

/// Take the time a `GET` takes, counted among those under way — over before it is answered, so
/// that a client which asks for the next as soon as it has this one is never counted twice.
fn wait_as_a_get(state: &State) {
    let now = state.getting.fetch_add(1, Ordering::SeqCst) + 1;
    state.most_getting.fetch_max(now, Ordering::SeqCst);
    let millis = state.get_millis.load(Ordering::Relaxed);
    std::thread::sleep(std::time::Duration::from_millis(millis));
    state.getting.fetch_sub(1, Ordering::SeqCst);
}

fn put(out: &mut TcpStream, state: &State, key: &str, seen: &Seen) {
    if let Some(status) = state.refuse_put.lock().unwrap().take() {
        let body = b"<Error><Code>Refused</Code><Message>as the test asked</Message></Error>";
        return respond(out, status, &[], body, true);
    }
    if state.dialect == Dialect::Azure && seen.blob_type.as_deref() != Some("BlockBlob") {
        let body = b"<Error><Code>MissingRequiredHeader</Code></Error>";
        return respond(out, 400, &[], body, true);
    }
    if state.dialect == Dialect::Google && (seen.if_match.is_some() || seen.if_none_match.is_some())
    {
        let body = b"<Error><Code>NotImplemented</Code><Message>not on a write</Message></Error>";
        return respond(out, 501, &[], body, true);
    }
    let conditional = seen.if_match.is_some() || seen.if_none_match.is_some();
    if let Some((status, body)) = state
        .no_conditions
        .lock()
        .unwrap()
        .clone()
        .filter(|_| conditional)
    {
        return respond(out, status, &[], body.as_bytes(), true);
    }
    // Held across the check and the write: a condition is worth something only if they are one.
    let mut objects = state.objects.lock().unwrap();
    let held = objects.get(key).map(|o| o.etag.clone());
    let generation = objects.get(key).map_or(0, |o| o.generation);
    if seen.if_match.is_some() && held.is_none() {
        let body = b"<Error><Code>NoSuchKey</Code><Message>The specified key does not exist.</Message></Error>";
        return respond(out, 404, &[], body, true);
    }
    let replaces_another = seen.if_match.is_some() && seen.if_match != held;
    let replaces_any = seen.if_none_match.as_deref() == Some("*") && held.is_some();
    // Google's: `0` is no object at all.
    let another_generation = seen
        .if_generation
        .as_ref()
        .is_some_and(|wanted| *wanted != generation.to_string());
    if replaces_another || replaces_any || another_generation {
        let body = b"<Error><Code>PreconditionFailed</Code><Message>At least one of the pre-conditions you specified did not hold</Message></Error>";
        return respond(out, 412, &[], body, true);
    }
    let n = state.versions.fetch_add(1, Ordering::Relaxed);
    let modified = state.clock.fetch_add(1, Ordering::Relaxed) + 1;
    let etag = format!("\"etag-{n}\"");
    objects.insert(
        key.to_string(),
        Stored {
            body: Arc::new(seen.body.clone()),
            etag: etag.clone(),
            generation: n + 1,
            modified,
            millis: 0,
        },
    );
    drop(objects);
    let mut headers = vec![("etag", etag.clone())];
    if state.dialect == Dialect::Google {
        headers.push(("x-goog-generation", (n + 1).to_string()));
    }
    let status = if state.dialect == Dialect::Azure {
        201
    } else {
        200
    };
    respond(out, status, &headers, b"", true)
}

/// A page as Azure writes one: ETags without their quotes, HTTP dates, a directory among the
/// blobs, and a marker that is empty when there is no more.
fn list_as_azure(out: &mut TcpStream, state: &State, params: &BTreeMap<String, String>) {
    let asked = |name: &str| params.get(name).cloned().unwrap_or_default();
    if (asked("restype"), asked("comp")) != ("container".into(), "list".into()) {
        let body = b"<Error><Code>InvalidQueryParameterValue</Code></Error>";
        return respond(out, 400, &[], body, true);
    }
    let (prefix, after) = (asked("prefix"), params.get("marker"));
    let escape = |text: &str| text.replace('&', "&amp;").replace('<', "&lt;");
    let objects = state.objects.lock().unwrap();
    let matching: Vec<(&String, &Stored)> = objects
        .iter()
        .filter(|(k, _)| k.starts_with(&prefix) && after.is_none_or(|after| *k > after))
        .collect();
    let keys = match state.page.load(Ordering::Relaxed) {
        0 => PAGE,
        keys => keys,
    };
    let page = &matching[..keys.min(matching.len())];
    let mut xml = String::from(
        "\u{feff}<?xml version=\"1.0\" encoding=\"utf-8\"?><EnumerationResults \
         ServiceEndpoint=\"http://x/\" ContainerName=\"lake\"><Blobs>",
    );
    xml.push_str(
        "<Blob><Name>marts</Name><Properties><Last-Modified>Thu, 24 Dec 2026 17:16:00 GMT\
         </Last-Modified><Etag>0x1</Etag><ResourceType>directory</ResourceType>\
         <Content-Length>0</Content-Length></Properties></Blob>",
    );
    for (key, o) in page {
        xml.push_str(&format!(
            "<Blob><Name>{}</Name><Properties><Creation-Time>x</Creation-Time><Last-Modified>{}\
             </Last-Modified><Etag>{}</Etag><ResourceType>file</ResourceType><Content-Length>{}\
             </Content-Length><Content-Type>text/csv</Content-Type></Properties><OrMetadata />\
             </Blob>",
            escape(key),
            http_time(o.modified),
            o.etag.replace('"', ""),
            o.body.len()
        ));
    }
    let next = match keys < matching.len() {
        true => escape(page[keys - 1].0),
        false => String::new(),
    };
    xml.push_str(&format!(
        "</Blobs><NextMarker>{next}</NextMarker></EnumerationResults>"
    ));
    respond(out, 200, &[], xml.as_bytes(), true);
}

fn list(out: &mut TcpStream, state: &State, params: &BTreeMap<String, String>) {
    if params.contains_key("continuation-token") {
        if let Some(body) = state.not_a_page.lock().unwrap().take() {
            return respond(out, 200, &[], body.as_bytes(), true);
        }
        for (key, body) in std::mem::take(&mut *state.published.lock().unwrap()) {
            match body {
                Some(body) => state.put(&key, body),
                None => drop(state.objects.lock().unwrap().remove(&key)),
            }
        }
    }
    let prefix = params.get("prefix").cloned().unwrap_or_default();
    let url = params.get("encoding-type").map(String::as_str) == Some("url");
    // A token is the last key of the page it was given with, and the next page is of the keys
    // after it as they are by then.
    let after = params.get("continuation-token");
    let escape = |text: &str| text.replace('&', "&amp;").replace('<', "&lt;");
    let objects = state.objects.lock().unwrap();
    let matching: Vec<(&String, &Stored)> = objects
        .iter()
        .filter(|(k, _)| k.starts_with(&prefix) && after.is_none_or(|after| *k > after))
        .collect();
    let keys = match state.page.load(Ordering::Relaxed) {
        0 => PAGE,
        keys => keys,
    };
    let page = &matching[..keys.min(matching.len())];
    let truncated = keys < matching.len();
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">",
    );
    xml.push_str(&format!(
        "<Name>{BUCKET}</Name><IsTruncated>{truncated}</IsTruncated>"
    ));
    if url {
        xml.push_str("<EncodingType>url</EncodingType>");
    }
    if truncated {
        xml.push_str(&format!(
            "<NextContinuationToken>{}</NextContinuationToken>",
            escape(page[keys - 1].0)
        ));
    }
    for (key, o) in page {
        let key = if url { encode(key) } else { escape(key) };
        let etag = if o.etag.is_empty() {
            String::new()
        } else {
            let generation = match state.dialect {
                Dialect::Google => format!("<Generation>{}</Generation>", o.generation),
                _ => String::new(),
            };
            format!("<ETag>{}</ETag>{generation}", o.etag.replace('"', "&quot;"))
        };
        xml.push_str(&format!(
            "<Contents><Key>{key}</Key><LastModified>{}</LastModified>{etag}<Size>{}</Size></Contents>",
            time(o.modified, o.millis),
            o.body.len()
        ));
    }
    xml.push_str("</ListBucketResult>");
    respond(out, 200, &[], xml.as_bytes(), true);
}

fn respond(out: &mut TcpStream, status: u16, headers: &[(&str, String)], body: &[u8], send: bool) {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        206 => "Partial Content",
        304 => "Not Modified",
        403 => "Forbidden",
        404 => "Not Found",
        412 => "Precondition Failed",
        _ => "Other",
    };
    let _ = write!(out, "HTTP/1.1 {status} {reason}\r\n");
    for (n, v) in headers {
        let _ = write!(out, "{n}: {v}\r\n");
    }
    // Neither of these has a body, and so neither says how long it is.
    if !matches!(status, 204 | 304) {
        let _ = write!(out, "content-length: {}\r\n", body.len());
    }
    let _ = write!(out, "connection: close\r\n\r\n");
    if send {
        let _ = out.write_all(body);
    }
    let _ = out.flush();
    let mut drain = [0u8; 1];
    let _ = out.set_read_timeout(Some(std::time::Duration::from_millis(1)));
    let _ = out.read(&mut drain);
}
