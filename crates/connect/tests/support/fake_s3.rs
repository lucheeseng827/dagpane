//! A stand-in for S3 on localhost, for the bucket source's tests: one bucket, `lake`, served
//! path-style from objects in memory — `ListObjectsV2` (two keys a page, so every listing of
//! more pages through its continuation tokens), `HEAD`, and `GET` with `Range` and `If-Match`.
//! It logs every request and counts the object bytes it sends.
//!
//! Included by each test binary that needs it: `#[path = "support/fake_s3.rs"] mod fake_s3;`.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub const BUCKET: &str = "lake";
const PAGE: usize = 2;

/// A request as it arrived.
#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    pub target: String,
    pub authorization: Option<String>,
    pub range: Option<String>,
    pub if_match: Option<String>,
}

#[derive(Clone)]
struct Stored {
    body: Arc<Vec<u8>>,
    etag: String,
    /// Seconds after 2026-11-14T00:00:00Z.
    modified: u64,
    /// Milliseconds into that second: a listing says them, a `HEAD` does not.
    millis: u32,
}

#[derive(Default)]
struct State {
    objects: Mutex<BTreeMap<String, Stored>>,
    requests: Mutex<Vec<Seen>>,
    sent: AtomicU64,
    clock: AtomicU64,
    versions: AtomicU64,
    /// Replace this object, with these bytes, when the next `GET` of it arrives.
    swap: Mutex<Option<(String, Vec<u8>)>>,
    /// Answer every request for an object with this status and error message.
    refusal: Mutex<Option<(u16, String)>>,
    /// Send `HEAD`s with neither `ETag` nor `Last-Modified`.
    bare_heads: std::sync::atomic::AtomicBool,
}

pub struct FakeS3 {
    addr: SocketAddr,
    state: Arc<State>,
}

impl FakeS3 {
    pub fn start() -> FakeS3 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(State::default());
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
        let at = self.state.clock.fetch_add(1, Ordering::Relaxed) + 1;
        self.put_at(key, body, at);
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
        let n = self.state.versions.fetch_add(1, Ordering::Relaxed);
        self.state.clock.fetch_max(at, Ordering::Relaxed);
        self.state.objects.lock().unwrap().insert(
            key.to_string(),
            Stored {
                body: Arc::new(body.into()),
                etag: format!("\"etag-{n}\""),
                modified: at,
                millis: 0,
            },
        );
    }

    /// Write `key` as a store that gives no ETag does.
    pub fn put_untagged(&self, key: &str, body: impl Into<Vec<u8>>) {
        self.put(key, body);
        if let Some(o) = self.state.objects.lock().unwrap().get_mut(key) {
            o.etag = String::new();
        }
    }

    /// Answer every request for an object with `status` and an S3 error whose message is
    /// `message`.
    pub fn refuse(&self, status: u16, message: &str) {
        *self.state.refusal.lock().unwrap() = Some((status, message.to_string()));
    }

    /// Answer `HEAD`s with neither validator, as a store that sends none does.
    pub fn bare_heads(&self) {
        self.state.bare_heads.store(true, Ordering::Relaxed);
    }

    pub fn delete(&self, key: &str) {
        self.state.objects.lock().unwrap().remove(key);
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
    };
    loop {
        let mut h = String::new();
        match reader.read_line(&mut h) {
            Ok(0) | Err(_) => break,
            Ok(_) if h == "\r\n" || h == "\n" => break,
            Ok(_) => {
                if let Some((name, value)) = h.split_once(':') {
                    let value = Some(value.trim().to_string());
                    match name.to_ascii_lowercase().as_str() {
                        "authorization" => seen.authorization = value,
                        "range" => seen.range = value,
                        "if-match" => seen.if_match = value,
                        _ => {}
                    }
                }
            }
        }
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
        .strip_prefix(&format!("/{BUCKET}"))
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
    if key.is_empty() {
        return list(&mut out, state, &params);
    }
    let key = decode(key);
    if let Some((status, message)) = state.refusal.lock().unwrap().clone() {
        let body = format!("<Error><Code>AccessDenied</Code><Message>{message}</Message></Error>");
        return respond(&mut out, status, &[], body.as_bytes(), method != "HEAD");
    }

    if method == "GET" {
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
                    modified: at,
                    millis: 0,
                },
            );
        }
    }
    let Some(object) = state.objects.lock().unwrap().get(&key).cloned() else {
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
    let mut headers = vec![("last-modified", http_time(object.modified))];
    if !object.etag.is_empty() {
        headers.push(("etag", object.etag.clone()));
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

fn list(out: &mut TcpStream, state: &State, params: &BTreeMap<String, String>) {
    let prefix = params.get("prefix").cloned().unwrap_or_default();
    let url = params.get("encoding-type").map(String::as_str) == Some("url");
    let start: usize = params
        .get("continuation-token")
        .map_or(0, |t| t.parse().unwrap());
    let objects = state.objects.lock().unwrap();
    let matching: Vec<(&String, &Stored)> = objects
        .iter()
        .filter(|(k, _)| k.starts_with(&prefix))
        .collect();
    let page = &matching[start.min(matching.len())..(start + PAGE).min(matching.len())];
    let truncated = start + PAGE < matching.len();
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">",
    );
    xml.push_str(&format!(
        "<Name>{BUCKET}</Name><IsTruncated>{truncated}</IsTruncated>"
    ));
    if truncated {
        xml.push_str(&format!(
            "<NextContinuationToken>{}</NextContinuationToken>",
            start + PAGE
        ));
    }
    for (key, o) in page {
        let key = if url {
            encode(key)
        } else {
            key.replace('&', "&amp;").replace('<', "&lt;")
        };
        let etag = if o.etag.is_empty() {
            String::new()
        } else {
            format!("<ETag>{}</ETag>", o.etag.replace('"', "&quot;"))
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
        206 => "Partial Content",
        403 => "Forbidden",
        404 => "Not Found",
        412 => "Precondition Failed",
        _ => "Other",
    };
    let _ = write!(out, "HTTP/1.1 {status} {reason}\r\n");
    for (n, v) in headers {
        let _ = write!(out, "{n}: {v}\r\n");
    }
    let _ = write!(
        out,
        "content-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    if send {
        let _ = out.write_all(body);
    }
    let _ = out.flush();
    let mut drain = [0u8; 1];
    let _ = out.set_read_timeout(Some(std::time::Duration::from_millis(1)));
    let _ = out.read(&mut drain);
}
