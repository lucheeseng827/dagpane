//! `status.json`: what the workers say of one source, and the only thing in a store that is ever
//! rewritten.
//!
//! Read by whichever release happens to be running beside the one that wrote it, so a field this
//! one does not know is ignored, and a status it cannot read is one that is not there: the worst
//! that follows is a source read once more.
//!
//! **It holds no secret**, and cannot be given one by a caller who follows its types: the origin is
//! [`Source::describe`](crate::Source::describe), which redacts, and a failure is made from a
//! [`SourceError`], whose text is held to the same rule. Everyone who may read a dashboard's rows
//! may read this.

use dagpane_core::Digest;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::path::{SnapshotFile, SourceKey};
use super::store::{Expect, Put, Store, StoreError};
use crate::label::Label;
use crate::text::capped;
use crate::SourceError;

/// The most bytes of a status read. One is a few hundred.
const MAX_STATUS: u64 = 256 * 1024;

/// The most characters of a text of somebody else's in a status. More than any
/// [`SourceError`] says, and little enough that four of them are well under [`MAX_STATUS`].
const MAX_TEXT: usize = 4000;

/// What the workers say of one source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// What the manifest of the worker that wrote this calls the source. Another app may read the
    /// same key under another name. The one field without which this is some other JSON.
    pub source: String,
    /// The origin, as [`Source::describe`](crate::Source::describe) has it on the worker.
    #[serde(default)]
    pub from: String,
    /// The worker that wrote this.
    #[serde(default)]
    pub worker: String,
    /// Its release.
    #[serde(default)]
    pub dagpane: String,
    /// How often it reads the source; `None` for one read once.
    #[serde(default)]
    pub every_secs: Option<u64>,
    /// When the last check that succeeded **began**, whether or not it found anything new. `0`
    /// when none has: see [`Status::checked`].
    #[serde(default, deserialize_with = "zero_when_null")]
    pub checked_unix_ms: u64,
    /// When a reader may say that nobody is reading the source any more. `None` for one read once:
    /// by every worker, since one that reads it once leaves what another has promised. A reader for
    /// which it is read once does not ask, see [`PublishedSource::read_once`].
    ///
    /// [`PublishedSource::read_once`]: super::PublishedSource::read_once
    #[serde(default)]
    pub expect_by_unix_ms: Option<u64>,
    /// The rows published last. `None` until some have been.
    #[serde(default)]
    pub snapshot: Option<Snapshot>,
    /// Why the source cannot be read now. `None` while it can.
    #[serde(default)]
    pub failing: Option<Failing>,
}

/// One publish of a source's rows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Its file, in the source's directory.
    #[serde(with = "as_text")]
    pub file: SnapshotFile,
    /// The engine's digest of the rows (`dagpane_core::frame::frame_digest`), taken before they
    /// were encoded: two releases that write Parquet differently agree about it.
    #[serde(with = "as_hex")]
    pub digest: Digest,
    /// How many rows.
    pub rows: u64,
    /// The file's length.
    pub bytes: u64,
    /// When the read that brought the rows began.
    pub read_unix_ms: u64,
    /// What the rows said of themselves in that read.
    #[serde(default, with = "as_label")]
    pub label: Option<Label>,
}

impl Snapshot {
    /// Whether rows that digest to `digest`, under `label`, are the ones published here, so that
    /// there is nothing to publish.
    pub fn holds(&self, digest: Digest, label: Option<&Label>) -> bool {
        self.digest == digest && self.label == label.and_then(kept)
    }
}

/// `label` as a status keeps it: one that says nothing is none, so that what is compared with a
/// published label is what publishing it would have made of it.
pub(super) fn kept(label: &Label) -> Option<Label> {
    let Label {
        table,
        version,
        withdrawn,
        made_unix_ms,
    } = label.clone();
    Label::read_back(table, version, withdrawn, made_unix_ms)
}

/// An origin that cannot be read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failing {
    /// When the first of the failures in a row was, up to this one.
    pub since_unix_ms: u64,
    /// Which of [`SourceError`]'s it is.
    pub kind: FailureKind,
    /// The error's reason.
    #[serde(default)]
    pub reason: String,
}

/// [`SourceError`]'s variants, as a status spells them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FailureKind {
    /// [`SourceError::Unreadable`].
    Unreadable,
    /// [`SourceError::Misconfigured`].
    Misconfigured,
    /// [`SourceError::Refused`].
    Refused,
    /// [`SourceError::Unreachable`], and any kind a later release adds: the one that says only
    /// that the rows did not come.
    #[serde(other)]
    Unreachable,
}

impl Failing {
    /// `error`, the origin having failed since `since_unix_ms`.
    pub fn new(error: &SourceError, since_unix_ms: u64) -> Failing {
        let (kind, reason) = match error {
            SourceError::Unreachable { reason, .. } => (FailureKind::Unreachable, reason),
            SourceError::Unreadable { reason, .. } => (FailureKind::Unreadable, reason),
            SourceError::Misconfigured { reason, .. } => (FailureKind::Misconfigured, reason),
            SourceError::Refused { reason, .. } => (FailureKind::Refused, reason),
        };
        Failing {
            since_unix_ms,
            kind,
            reason: capped(reason, MAX_TEXT).into_owned(),
        }
    }

    /// The error the worker met, of the source it calls `from`. Its text is held to one line:
    /// whoever may write to the store wrote it, and it goes to a log and a page.
    pub fn error(&self, from: &str) -> SourceError {
        let source = capped(from, MAX_TEXT).into_owned();
        let reason = capped(&self.reason, MAX_TEXT).into_owned();
        match self.kind {
            FailureKind::Unreachable => SourceError::Unreachable { source, reason },
            FailureKind::Unreadable => SourceError::Unreadable { source, reason },
            FailureKind::Misconfigured => SourceError::Misconfigured { source, reason },
            FailureKind::Refused => SourceError::Refused { source, reason },
        }
    }
}

impl Status {
    /// A status read back, or `None` for bytes that are not one — cut short, another format, a
    /// snapshot whose file is no file a snapshot has.
    pub fn parse(json: &[u8]) -> Option<Status> {
        serde_json::from_slice(json).ok()
    }

    /// The JSON written.
    pub fn to_json(&self) -> Vec<u8> {
        let mut json = serde_json::to_vec(self).unwrap_or_default();
        json.push(b'\n');
        json
    }

    /// When the last check that succeeded began, or `None` when none has.
    pub fn checked(&self) -> Option<u64> {
        (self.checked_unix_ms > 0).then_some(self.checked_unix_ms)
    }
}

/// A source's status as one read of the store found it, and what a write that replaces it is to
/// expect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusRead {
    /// The status; `None` when there is none, or what is there is not one.
    pub status: Option<Status>,
    /// The object's ETag, whatever it holds; `None` when there is no object.
    etag: Option<String>,
}

impl StatusRead {
    /// What a status written over this one expects to find: this one. A write that is then
    /// [`Put::Lost`] lost to somebody who wrote, or deleted, since.
    pub fn expect(&self) -> Expect<'_> {
        match &self.etag {
            Some(etag) => Expect::Tag(etag),
            None => Expect::Absent,
        }
    }
}

/// Read `key`'s status.
///
/// # Errors
///
/// [`StoreError`]; [`StoreError::Denied`] may be how the store says that there is none.
pub fn read_status(store: &dyn Store, key: &SourceKey) -> Result<StatusRead, StoreError> {
    match store.get(&key.status(), MAX_STATUS) {
        Ok(Some(got)) => Ok(StatusRead {
            status: Status::parse(&got.bytes),
            etag: Some(got.etag),
        }),
        Ok(None) => Ok(StatusRead {
            status: None,
            etag: None,
        }),
        // No status is this long, so it is something else under the name: to be written over, like
        // anything else there that is not a status, and not a reason for a source to stand still.
        Err(StoreError::TooLarge { .. }) => Ok(StatusRead {
            status: None,
            etag: Some(String::new()),
        }),
        Err(e) => Err(e),
    }
}

/// Write `key`'s status, if the store still holds what is [`Expect`]ed.
///
/// # Errors
///
/// [`StoreError`]. [`Put::Lost`] is not one.
pub fn write_status(
    store: &dyn Store,
    key: &SourceKey,
    status: &Status,
    expect: Expect<'_>,
) -> Result<Put, StoreError> {
    store.put(&key.status(), &status.to_json(), expect)
}

/// `null` for a count of milliseconds is `0`: a reader need not fail over which of the two a
/// writer chose for "never".
fn zero_when_null<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    Ok(Option::<u64>::deserialize(d)?.unwrap_or(0))
}

mod as_text {
    use super::*;

    pub fn serialize<S: Serializer>(file: &SnapshotFile, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(file)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<SnapshotFile, D::Error> {
        let name = String::deserialize(d)?;
        SnapshotFile::parse(&name)
            .ok_or_else(|| serde::de::Error::custom("not the name of a snapshot"))
    }
}

mod as_hex {
    use super::*;

    pub fn serialize<S: Serializer>(digest: &Digest, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&digest.to_hex())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Digest, D::Error> {
        let hex = String::deserialize(d)?;
        Digest::from_hex(&hex).ok_or_else(|| serde::de::Error::custom("not a digest"))
    }
}

mod as_label {
    use super::*;

    /// A [`Label`]'s fields. The type itself has no JSON of its own: what a page shows of one is
    /// the page's to say, and this is what a store keeps.
    #[derive(Serialize, Deserialize)]
    struct Fields {
        #[serde(default)]
        table: Option<String>,
        #[serde(default)]
        version: Option<String>,
        #[serde(default)]
        withdrawn: bool,
        #[serde(default)]
        made_unix_ms: Option<u64>,
    }

    pub fn serialize<S: Serializer>(label: &Option<Label>, s: S) -> Result<S::Ok, S::Error> {
        label
            .as_ref()
            .map(|label| Fields {
                table: label.table.clone(),
                version: label.version.clone(),
                withdrawn: label.withdrawn,
                made_unix_ms: label.made_unix_ms,
            })
            .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Label>, D::Error> {
        Ok(Option::<Fields>::deserialize(d)?
            .and_then(|f| Label::read_back(f.table, f.version, f.withdrawn, f.made_unix_ms)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest() -> Digest {
        Digest::from_hex("0123456789abcdef0123456789abcdef").unwrap()
    }

    fn status() -> Status {
        Status {
            source: "orders".into(),
            from: "query on postgres://db:5432/sales".into(),
            worker: "worker-0-000000000000beef".into(),
            dagpane: "0.5.0".into(),
            every_secs: Some(30),
            checked_unix_ms: 1_794_636_721_000,
            expect_by_unix_ms: Some(1_794_636_961_000),
            snapshot: Some(Snapshot {
                file: SnapshotFile::new(1_794_636_720_900, digest()),
                digest: digest(),
                rows: 3,
                bytes: 812,
                read_unix_ms: 1_794_636_720_900,
                label: Some(Label {
                    table: Some("marts/revenue".into()),
                    version: Some("v20261130T040000Z".into()),
                    withdrawn: false,
                    made_unix_ms: Some(1_794_636_000_000),
                }),
            }),
            failing: Some(Failing {
                since_unix_ms: 1_794_636_800_000,
                kind: FailureKind::Unreachable,
                reason: "connection refused".into(),
            }),
        }
    }

    /// The bytes themselves: two releases read each other's, so this is a format and not a detail.
    #[test]
    fn a_status_is_written_as_the_format_says() {
        assert_eq!(
            String::from_utf8(status().to_json()).unwrap(),
            concat!(
                r#"{"source":"orders","from":"query on postgres://db:5432/sales","#,
                r#""worker":"worker-0-000000000000beef","dagpane":"0.5.0","every_secs":30,"#,
                r#""checked_unix_ms":1794636721000,"expect_by_unix_ms":1794636961000,"#,
                r#""snapshot":{"file":"1794636720900-0123456789abcdef0123456789abcdef.parquet","#,
                r#""digest":"0123456789abcdef0123456789abcdef","rows":3,"bytes":812,"#,
                r#""read_unix_ms":1794636720900,"label":{"table":"marts/revenue","#,
                r#""version":"v20261130T040000Z","withdrawn":false,"made_unix_ms":1794636000000}},"#,
                r#""failing":{"since_unix_ms":1794636800000,"kind":"unreachable","#,
                r#""reason":"connection refused"}}"#,
                "\n"
            )
        );
        assert_eq!(Status::parse(&status().to_json()), Some(status()));
        let bare = Status {
            every_secs: None,
            checked_unix_ms: 0,
            expect_by_unix_ms: None,
            snapshot: None,
            failing: None,
            ..status()
        };
        let json = String::from_utf8(bare.to_json()).unwrap();
        assert!(
            json.contains(r#""every_secs":null,"checked_unix_ms":0,"expect_by_unix_ms":null,"snapshot":null,"failing":null"#),
            "{json}"
        );
        assert_eq!(Status::parse(json.as_bytes()), Some(bare.clone()));
        assert_eq!(
            (bare.checked(), status().checked()),
            (None, Some(1_794_636_721_000))
        );
    }

    #[test]
    fn fields_of_a_later_release_are_ignored_and_a_failure_of_a_new_kind_is_still_one() {
        let mut json: serde_json::Value = serde_json::from_slice(&status().to_json()).unwrap();
        json["encryption"] = serde_json::json!({"key": "k"});
        json["snapshot"]["columns"] = serde_json::json!(["a"]);
        json["snapshot"]["label"]["owner"] = serde_json::json!("finance");
        json["failing"]["kind"] = serde_json::json!("throttled");
        assert_eq!(Status::parse(json.to_string().as_bytes()), Some(status()));
    }

    #[test]
    fn what_is_not_a_status_is_no_status() {
        let whole = status().to_json();
        for bad in [
            &b""[..],
            b"null",
            b"[]",
            b"<Error/>",
            &whole[..whole.len() / 2],
            b"{}",
            br#"{"source":"a","snapshot":{"file":"../../other.parquet","digest":"0123456789abcdef0123456789abcdef","rows":1,"bytes":1,"read_unix_ms":1}}"#,
            br#"{"source":"a","snapshot":{"file":"1794636720900-0123456789abcdef0123456789abcdef.parquet","digest":"zz","rows":1,"bytes":1,"read_unix_ms":1}}"#,
            br#"{"source":"a","snapshot":{"file":"1794636720900-0123456789abcdef0123456789abcdef.parquet"}}"#,
            br#"{"source":"a","checked_unix_ms":-4}"#,
        ] {
            assert_eq!(Status::parse(bad), None, "{:?}", String::from_utf8_lossy(bad));
        }
        assert!(Status::parse(br#"{"source":"a"}"#).is_some());
    }

    #[test]
    fn a_failure_keeps_its_kind_and_its_reason_and_one_line_of_either() {
        let source = || "url https://api/x".to_string();
        let reason = || "no".to_string();
        for error in [
            SourceError::Unreachable {
                source: source(),
                reason: reason(),
            },
            SourceError::Unreadable {
                source: source(),
                reason: reason(),
            },
            SourceError::Misconfigured {
                source: source(),
                reason: reason(),
            },
            SourceError::Refused {
                source: source(),
                reason: reason(),
            },
        ] {
            let failing = Failing::new(&error, 5);
            assert_eq!(failing.since_unix_ms, 5);
            assert_eq!(failing.error("url https://api/x"), error);
        }
        let forged = Failing {
            since_unix_ms: 0,
            kind: FailureKind::Refused,
            reason: "a\nERROR b".into(),
        };
        let said = forged.error("x\ny").to_string();
        assert!(!said.contains('\n'), "{said}");
    }

    #[test]
    fn the_same_rows_under_another_label_are_another_publish() {
        let held = status().snapshot.unwrap();
        assert!(held.holds(digest(), held.label.as_ref()));
        assert!(!held.holds(digest(), None));
        assert!(!held.holds(Digest::EMPTY, held.label.as_ref()));
        // A label that says nothing is not another label than none, or it would be published
        // again at every check.
        let bare = Snapshot {
            label: None,
            ..held
        };
        assert!(bare.holds(digest(), Some(&Label::default())));
    }
}
