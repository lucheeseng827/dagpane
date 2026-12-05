//! A `ListObjectsV2` page, and an S3 error body, read from their XML.
//!
//! Listings are asked for with `encoding-type=url`, so a key arrives percent-encoded and is
//! decoded here: no key a publisher writes can confuse the XML around it.

use quick_xml::events::Event;
use quick_xml::Reader;

/// One object a listing names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Object {
    /// The whole key, decoded.
    pub key: String,
    /// As S3 sends it, quotes included.
    pub etag: String,
    pub size: u64,
    /// ISO 8601 in UTC, as S3 writes it. Compared as text: one store writes one format.
    pub last_modified: String,
}

/// A page of a listing, and the token for the next one if it was cut short.
#[derive(Debug, Default)]
pub(crate) struct Page {
    pub objects: Vec<Object>,
    pub next: Option<String>,
}

/// Read a `ListBucketResult`.
pub(crate) fn page(xml: &[u8]) -> Result<Page, String> {
    let mut page = Page::default();
    let mut truncated = false;
    let mut path: Vec<Vec<u8>> = Vec::new();
    let mut text = String::new();
    let mut current: Option<Partial> = None;
    walk(xml, |event| {
        match event {
            Item::Start(name) => {
                if name == b"Contents" && path.len() == 1 {
                    current = Some(Partial::default());
                }
                path.push(name.to_vec());
                text.clear();
            }
            Item::Text(t) => text.push_str(t),
            Item::End => {
                let name = path.pop().unwrap_or_default();
                match (path.len(), name.as_slice()) {
                    (1, b"IsTruncated") => truncated = text.trim() == "true",
                    (1, b"NextContinuationToken") => page.next = Some(text.trim().to_string()),
                    (1, b"Contents") => {
                        let partial = current.take().unwrap_or_default();
                        page.objects.push(partial.finish()?);
                    }
                    (2, field) if path.get(1).map(Vec::as_slice) == Some(b"Contents") => {
                        if let Some(partial) = current.as_mut() {
                            partial.set(field, &text)?;
                        }
                    }
                    _ => {}
                }
                text.clear();
            }
        }
        Ok(())
    })?;
    // A body that stops inside an element is a listing cut short, whatever it says of itself:
    // taking it would select from part of the prefix.
    if !path.is_empty() {
        return Err("the listing ends inside an open element".into());
    }
    if !truncated {
        page.next = None;
    } else if page.next.as_deref().is_none_or(str::is_empty) {
        return Err("the listing says it is cut short but gives no token to continue it".into());
    }
    Ok(page)
}

/// The `Code` and `Message` of an S3 error body, when it is one.
pub(crate) fn error(xml: &[u8]) -> Option<String> {
    let (mut code, mut message) = (None, None);
    let mut path: Vec<Vec<u8>> = Vec::new();
    let mut text = String::new();
    // A body cut short — only its first few KiB are read — still has its code: what was read
    // before the cut is kept, and the cut itself is not an error here.
    let _ = walk(xml, |event| {
        match event {
            Item::Start(name) => {
                path.push(name.to_vec());
                text.clear();
            }
            Item::Text(t) => text.push_str(t),
            Item::End => {
                let name = path.pop().unwrap_or_default();
                if path.len() == 1 && path[0] == b"Error" {
                    match name.as_slice() {
                        b"Code" => code = Some(text.trim().to_string()),
                        b"Message" => message = Some(text.trim().to_string()),
                        _ => {}
                    }
                }
                text.clear();
            }
        }
        Ok(())
    });
    match (code, message) {
        (Some(c), Some(m)) => Some(format!("{c}: {m}")),
        (Some(c), None) => Some(c),
        (None, Some(m)) => Some(m),
        (None, None) => None,
    }
}

#[derive(Default)]
struct Partial {
    key: Option<String>,
    etag: Option<String>,
    size: Option<u64>,
    last_modified: Option<String>,
}

impl Partial {
    fn set(&mut self, field: &[u8], text: &str) -> Result<(), String> {
        let text = text.trim();
        match field {
            b"Key" => self.key = Some(percent_decode(text)?),
            b"ETag" => self.etag = Some(text.to_string()),
            b"Size" => {
                self.size = Some(
                    text.parse()
                        .map_err(|_| format!("an object's size is {text:?}, not a number"))?,
                )
            }
            b"LastModified" => self.last_modified = Some(text.to_string()),
            _ => {}
        }
        Ok(())
    }

    fn finish(self) -> Result<Object, String> {
        let key = self.key.ok_or("an object in the listing has no key")?;
        Ok(Object {
            etag: self.etag.unwrap_or_default(),
            size: self
                .size
                .ok_or_else(|| format!("object `{key}` in the listing has no size"))?,
            last_modified: self
                .last_modified
                .ok_or_else(|| format!("object `{key}` in the listing has no modification time"))?,
            key,
        })
    }
}

enum Item<'a> {
    Start(&'a [u8]),
    Text(&'a str),
    End,
}

/// Every element start and end, and the text between them with its entities resolved. A
/// self-closing element is a start and an end.
fn walk(xml: &[u8], mut on: impl FnMut(Item<'_>) -> Result<(), String>) -> Result<(), String> {
    let mut reader = Reader::from_reader(xml);
    let mut buf = Vec::new();
    loop {
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|e| format!("not XML: {e}"))?;
        match event {
            Event::Start(e) => on(Item::Start(e.local_name().as_ref()))?,
            Event::Empty(e) => {
                on(Item::Start(e.local_name().as_ref()))?;
                on(Item::End)?;
            }
            Event::End(_) => on(Item::End)?,
            Event::Text(t) => {
                let t = t.decode().map_err(|e| format!("not text: {e}"))?;
                on(Item::Text(&t))?;
            }
            Event::CData(t) => {
                let t = t.decode().map_err(|e| format!("not text: {e}"))?;
                on(Item::Text(&t))?;
            }
            Event::GeneralRef(r) => {
                let resolved = match r.resolve_char_ref().map_err(|e| format!("{e}"))? {
                    Some(c) => c.to_string(),
                    None => match r.decode().map_err(|e| format!("{e}"))?.as_ref() {
                        "amp" => "&".into(),
                        "lt" => "<".into(),
                        "gt" => ">".into(),
                        "quot" => "\"".into(),
                        "apos" => "'".into(),
                        other => return Err(format!("an unknown entity `&{other};`")),
                    },
                };
                on(Item::Text(&resolved))?;
            }
            Event::Eof => return Ok(()),
            _ => {}
        }
        buf.clear();
    }
}

/// A key as `encoding-type=url` sends it, decoded: `%XX` escapes, and `+` for a space.
fn percent_decode(s: &str) -> Result<String, String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = bytes
                    .get(i + 1..i + 3)
                    .and_then(|h| std::str::from_utf8(h).ok())
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                    .ok_or_else(|| format!("a key in the listing is not URL-encoded: {s:?}"))?;
                out.push(hex);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| format!("a key in the listing is not UTF-8: {s:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>acme-lake</Name>
  <Prefix>marts%2Forders%2F</Prefix>
  <KeyCount>2</KeyCount>
  <MaxKeys>1000</MaxKeys>
  <EncodingType>url</EncodingType>
  <IsTruncated>true</IsTruncated>
  <NextContinuationToken>1ueGcxLPRx1Tr/XYExHnhbYLgveDs2J/wm36Hy4vbOwM=</NextContinuationToken>
  <Contents>
    <Key>marts/orders/dt%3D2026-11-13/part+0%26b.parquet</Key>
    <LastModified>2026-11-13T06:12:00.000Z</LastModified>
    <ETag>&quot;9b2cf535f27731c974343645a3985328&quot;</ETag>
    <Size>4200</Size>
    <StorageClass>STANDARD</StorageClass>
  </Contents>
  <Contents>
    <Key>marts/orders/_SUCCESS</Key>
    <LastModified>2026-11-13T06:13:00.000Z</LastModified>
    <ETag>&#34;d41d8cd98f00b204e9800998ecf8427e&#34;</ETag>
    <Size>0</Size>
  </Contents>
</ListBucketResult>"#;

    #[test]
    fn reads_a_page_with_encoded_keys_and_escaped_etags() {
        let p = page(PAGE.as_bytes()).unwrap();
        assert_eq!(
            p.next.as_deref(),
            Some("1ueGcxLPRx1Tr/XYExHnhbYLgveDs2J/wm36Hy4vbOwM=")
        );
        assert_eq!(
            p.objects[0],
            Object {
                key: "marts/orders/dt=2026-11-13/part 0&b.parquet".into(),
                etag: "\"9b2cf535f27731c974343645a3985328\"".into(),
                size: 4200,
                last_modified: "2026-11-13T06:12:00.000Z".into(),
            }
        );
        assert_eq!(p.objects[1].etag, "\"d41d8cd98f00b204e9800998ecf8427e\"");
        assert_eq!(p.objects[1].size, 0);
    }

    #[test]
    fn a_last_page_has_no_token_and_a_cut_page_must_have_one() {
        let last = PAGE.replace("<IsTruncated>true", "<IsTruncated>false");
        assert_eq!(page(last.as_bytes()).unwrap().next, None);
        let tokenless = PAGE.replace(
            "<NextContinuationToken>1ueGcxLPRx1Tr/XYExHnhbYLgveDs2J/wm36Hy4vbOwM=</NextContinuationToken>",
            "",
        );
        assert!(page(tokenless.as_bytes()).unwrap_err().contains("no token"));
        assert!(
            page(b"<ListBucketResult><Contents><Key>a</Key></Contents></ListBucketResult>")
                .unwrap_err()
                .contains("no size")
        );
        assert!(page(b"not <xml").is_err());
        // Cut off mid-listing: refused, though it says it is the last page.
        let cut = PAGE.replace("<IsTruncated>true", "<IsTruncated>false");
        let cut = &cut[..cut.find("<Key>marts/orders/_SUCCESS").unwrap()];
        assert!(page(cut.as_bytes()).unwrap_err().contains("open element"));
    }

    #[test]
    fn reads_an_error_body() {
        let body = b"<?xml version=\"1.0\"?><Error><Code>AccessDenied</Code><Message>Access Denied</Message><RequestId>X</RequestId></Error>";
        assert_eq!(error(body).as_deref(), Some("AccessDenied: Access Denied"));
        assert_eq!(error(b"<html>nope</html>"), None);
    }
}
