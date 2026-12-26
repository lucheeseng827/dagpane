//! A `ListObjectsV2` page, an S3 error body, and the elements STS answers with, read from their
//! XML.
//!
//! Listings are asked for with `encoding-type=url`, so a key arrives percent-encoded and is
//! decoded here: no key a publisher writes can confuse the XML around it. A store that does not do
//! that does not say `EncodingType` either, and its keys are taken as they come.

use quick_xml::events::Event;
use quick_xml::Reader;

/// One object a listing names, or a `HEAD` describes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    /// The whole key, decoded.
    pub key: String,
    /// As the store sends it, quotes included. Empty from a store that sends none, and from
    /// Google Cloud Storage with the object's generation after an `@`.
    pub etag: String,
    /// Its length in bytes.
    pub size: u64,
    /// As the store writes it: ISO 8601 in UTC in a listing, an HTTP date from a `HEAD`.
    pub last_modified: String,
}

/// A page of a listing, and the token for the next one if it was cut short.
#[derive(Debug, Default)]
pub(crate) struct Page {
    pub objects: Vec<Object>,
    pub next: Option<String>,
}

/// Read a `ListBucketResult`, and nothing else: an answer that is not one names no objects, which
/// is not a prefix, or the rest of one, that has none.
pub(crate) fn page(xml: &[u8]) -> Result<Page, String> {
    let mut page = Page::default();
    let (mut listing, mut truncated, mut encoded) = (false, false, false);
    let mut path: Vec<Vec<u8>> = Vec::new();
    let mut text = String::new();
    let mut current: Option<Partial> = None;
    walk(xml, |event| {
        match event {
            Item::Start(name) => {
                listing |= path.is_empty() && name == b"ListBucketResult";
                if name == b"Contents" && path.len() == 1 {
                    current = Some(Partial::default());
                }
                path.push(name.to_vec());
                text.clear();
            }
            Item::Encoded => {}
            Item::Text(t) => text.push_str(t),
            Item::End => {
                let name = path.pop().unwrap_or_default();
                match (path.len(), name.as_slice()) {
                    (1, b"IsTruncated") => truncated = text.trim() == "true",
                    (1, b"EncodingType") => encoded = text.trim() == "url",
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
    if !listing {
        return Err("the answer is not one".into());
    }
    // A store encodes keys only when it says it has: one that passes over `encoding-type` sends
    // them as they are, and in those a `+` is a plus and a `%` is a percent sign.
    if encoded {
        for object in &mut page.objects {
            object.key = percent_decode(&object.key)?;
        }
    }
    if !truncated {
        page.next = None;
    } else if page.next.as_deref().is_none_or(str::is_empty) {
        return Err("the listing says it is cut short but gives no token to continue it".into());
    }
    Ok(page)
}

/// Read Azure's `EnumerationResults`, held to the same as [`page`]. It says it was cut short by
/// giving a `NextMarker`, and that it was not with an empty one.
pub(crate) fn azure_page(xml: &[u8]) -> Result<Page, String> {
    let mut page = Page::default();
    let (mut listing, mut marked) = (false, false);
    let mut path: Vec<Vec<u8>> = Vec::new();
    let mut text = String::new();
    let mut current: Option<Partial> = None;
    // A name XML cannot hold is percent-encoded, and says so; any other is as it is.
    let mut encoded = false;
    walk(xml, |event| {
        match event {
            Item::Start(name) => {
                listing |= path.is_empty() && name == b"EnumerationResults";
                if name == b"Blob" && path.len() == 2 {
                    current = Some(Partial::default());
                }
                path.push(name.to_vec());
                text.clear();
                encoded = false;
            }
            Item::Encoded => encoded = true,
            Item::Text(t) => text.push_str(t),
            Item::End => {
                let name = path.pop().unwrap_or_default();
                match (path.len(), name.as_slice()) {
                    (1, b"NextMarker") => {
                        marked = true;
                        page.next = Some(text.trim().to_string()).filter(|m| !m.is_empty());
                    }
                    (2, b"Blob") => {
                        let partial = current.take().unwrap_or_default();
                        if !partial.directory {
                            page.objects.push(partial.finish()?);
                        }
                    }
                    (3, b"Name") => {
                        if let Some(partial) = current.as_mut() {
                            if encoded {
                                // A `+` in one is a plus.
                                text = percent_decode(&text.replace('+', "%2B"))?;
                            }
                            partial.set(b"Name", &text)?;
                        }
                    }
                    (4, field) if path[3] == b"Properties" => {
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
    if !path.is_empty() {
        return Err("the listing ends inside an open element".into());
    }
    if !listing {
        return Err("the answer is not one".into());
    }
    if !marked {
        return Err("the listing does not say whether it is all of it".into());
    }
    Ok(page)
}

/// The `Code` and `Message` of an error's body, when it is one: S3's, Google's and Azure's are the
/// same two elements.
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
            Item::Encoded => {}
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

/// The children of the first element called `parent`, wherever it is: each one's name and text.
/// Empty when there is no such element. What STS answers with — its `Credentials`, or its
/// `Error` — is one flat element inside others.
pub(crate) fn children(xml: &[u8], parent: &[u8]) -> Result<Vec<(String, String)>, String> {
    let mut found = Vec::new();
    let mut path: Vec<Vec<u8>> = Vec::new();
    // How deep `parent` is while inside it, and whether it is behind us.
    let (mut inside, mut done) = (None, false);
    let mut text = String::new();
    walk(xml, |event| {
        match event {
            Item::Start(name) => {
                path.push(name.to_vec());
                if inside.is_none() && !done && name == parent {
                    inside = Some(path.len());
                }
                text.clear();
            }
            Item::Encoded => {}
            Item::Text(t) => text.push_str(t),
            Item::End => {
                let depth = path.len();
                let name = path.pop().unwrap_or_default();
                match inside {
                    Some(at) if depth == at => (inside, done) = (None, true),
                    Some(at) if depth == at + 1 => found.push((
                        String::from_utf8_lossy(&name).into_owned(),
                        text.trim().to_string(),
                    )),
                    _ => {}
                }
                text.clear();
            }
        }
        Ok(())
    })?;
    if !path.is_empty() {
        return Err("the document ends inside an open element".into());
    }
    Ok(found)
}

#[derive(Default)]
struct Partial {
    key: Option<String>,
    etag: Option<String>,
    size: Option<u64>,
    last_modified: Option<String>,
    /// Google's, and no other store's.
    generation: Option<String>,
    /// Azure's, for a store with real directories: they are listed among the blobs in them.
    directory: bool,
}

impl Partial {
    fn set(&mut self, field: &[u8], text: &str) -> Result<(), String> {
        if matches!(field, b"Key" | b"Name") {
            self.key = Some(text.to_string());
            return Ok(());
        }
        let text = text.trim();
        match field {
            b"ETag" => self.etag = Some(text.to_string()),
            b"Generation" => self.generation = Some(text.to_string()),
            b"ResourceType" => self.directory = text == "directory",
            // Azure's listing leaves out the quotes that every other answer of its has.
            b"Etag" => {
                self.etag = Some(match text {
                    "" => String::new(),
                    quoted if quoted.starts_with('"') => quoted.to_string(),
                    bare => format!("\"{bare}\""),
                })
            }
            b"Size" | b"Content-Length" => {
                self.size = Some(
                    text.parse()
                        .map_err(|_| format!("an object's size is {text:?}, not a number"))?,
                )
            }
            b"LastModified" | b"Last-Modified" => self.last_modified = Some(text.to_string()),
            _ => {}
        }
        Ok(())
    }

    fn finish(self) -> Result<Object, String> {
        let key = self.key.ok_or("an object in the listing has no key")?;
        Ok(Object {
            etag: super::service::google_tag(
                &self.etag.unwrap_or_default(),
                self.generation.as_deref(),
            ),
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
    /// The element just started says its text is percent-encoded: Azure's `Encoded="true"`.
    Encoded,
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
            Event::Start(e) => {
                on(Item::Start(e.local_name().as_ref().as_bytes()))?;
                let encoded = e
                    .try_get_attribute("Encoded")
                    .map_err(|e| format!("not XML: {e}"))?;
                if encoded.is_some_and(|a| a.value.as_ref() == "true") {
                    on(Item::Encoded)?;
                }
            }
            Event::Empty(e) => {
                on(Item::Start(e.local_name().as_ref().as_bytes()))?;
                on(Item::End)?;
            }
            Event::End(_) => on(Item::End)?,
            // The text as the document has it, entities aside (they arrive as `GeneralRef`):
            // `as_ref`, not `xml10_content`, which would also rewrite line ends inside a key.
            Event::Text(t) => on(Item::Text(t.as_ref()))?,
            Event::CData(t) => on(Item::Text(t.as_ref()))?,
            Event::GeneralRef(r) => {
                let resolved = match r.resolve_char_ref().map_err(|e| format!("{e}"))? {
                    Some(c) => c.to_string(),
                    None => match r.as_ref() {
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
pub(super) fn percent_decode(s: &str) -> Result<String, String> {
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

    /// Azure encodes the names XML cannot hold, and those alone.
    #[test]
    fn an_azure_name_is_decoded_when_it_says_it_is_encoded() {
        let blob = |name: &str| {
            format!(
                "<Blob>{name}<Properties><Last-Modified>x</Last-Modified><Etag>0x1</Etag>\
                 <Content-Length>1</Content-Length></Properties></Blob>"
            )
        };
        let xml = format!(
            "<EnumerationResults><Blobs>{}{}{}</Blobs><NextMarker /></EnumerationResults>",
            blob("<Name Encoded=\"true\">a%EF%BF%BF+b%25.csv</Name>"),
            blob("<Name>a%25+b.csv</Name>"),
            blob("<Name Encoded=\"false\">%41.csv</Name>"),
        );
        let page = azure_page(xml.as_bytes()).unwrap();
        let keys: Vec<&str> = page.objects.iter().map(|o| &*o.key).collect();
        assert_eq!(keys, ["a\u{ffff}+b%.csv", "a%25+b.csv", "%41.csv"]);
    }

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

    /// `<EncodingType>` is how a store says it did as it was asked. In keys that were not
    /// encoded, what looks like an encoding is part of the name.
    #[test]
    fn a_key_is_decoded_only_when_the_store_says_it_is_encoded() {
        let raw = PAGE.replace("<EncodingType>url</EncodingType>", "");
        for key in ["a+b.csv", "50%.csv", "50%25.csv", " a b", "\u{e9}"] {
            let raw = raw.replace("marts/orders/dt%3D2026-11-13/part+0%26b.parquet", key);
            assert_eq!(page(raw.as_bytes()).unwrap().objects[0].key, key);
        }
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
        // Whole, and none of them a listing: a store that failed after it had said `200`, a page
        // from something in front of it, and nothing at all.
        for other in [
            "<?xml version=\"1.0\"?><Error><Code>InternalError</Code></Error>",
            "<html><body>sign in</body></html>",
            "upstream timed out",
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "",
        ] {
            assert!(page(other.as_bytes()).unwrap_err().contains("not one"));
        }
        // Cut off mid-listing: refused, though it says it is the last page.
        let cut = PAGE.replace("<IsTruncated>true", "<IsTruncated>false");
        let cut = &cut[..cut.find("<Key>marts/orders/_SUCCESS").unwrap()];
        assert!(page(cut.as_bytes()).unwrap_err().contains("open element"));
    }

    #[test]
    fn reads_the_children_of_one_element_wherever_it_is() {
        let body = br#"<R xmlns="https://sts.amazonaws.com/doc/2011-06-15/"><Result>
            <Other><SessionToken>not this</SessionToken></Other>
            <Credentials>
              <SessionToken>AQo&amp;b==</SessionToken>
              <Expiration>2026-10-24T23:00:23Z</Expiration>
            </Credentials>
            <Provider>arn</Provider>
            <Credentials><SessionToken>nor this</SessionToken></Credentials>
          </Result></R>"#;
        assert_eq!(
            children(body, b"Credentials").unwrap(),
            [
                ("SessionToken".to_string(), "AQo&b==".to_string()),
                ("Expiration".to_string(), "2026-10-24T23:00:23Z".to_string()),
            ]
        );
        assert_eq!(children(body, b"Error").unwrap(), []);
        assert!(children(b"<R><Credentials><SessionToken>cut", b"Credentials").is_err());
        assert!(children(b"nope <", b"Credentials").is_err());
    }

    #[test]
    fn reads_an_error_body() {
        let body = b"<?xml version=\"1.0\"?><Error><Code>AccessDenied</Code><Message>Access Denied</Message><RequestId>X</RequestId></Error>";
        assert_eq!(error(body).as_deref(), Some("AccessDenied: Access Denied"));
        assert_eq!(error(b"<html>nope</html>"), None);
    }
}
