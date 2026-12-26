//! One `[[source]]`, apart from the app it is in: read exactly as an app holds it, and named by what
//! decides its rows.
//!
//! A compile reads each of its sources through [`SourceReader`], and so does whatever reads one on
//! an app's behalf without compiling it — `dagpane worker`, which publishes what it read for other
//! processes to serve. They are one function so that they cannot come to differ: rows sorted here
//! and not there, or a column dropped in one, would be two dashboards from one manifest.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use dagpane_connect::{Label, Loaded, Source, SourceError, Version};
use dagpane_core::frame::Frame;

use crate::declared::Declared;
use crate::manifest::{
    build_source, declaration, order_by_holds, source_builder, ManifestError, SourceSpec,
};

/// Whether a worker reads this source on behalf of the processes that serve it: one whose rows
/// come from somewhere else — `http`, `sql` or `bucket`. A file is part of the app, beside its
/// manifest wherever that is deployed, and a pushed source is written to and not read.
pub fn is_pulled(spec: &SourceSpec) -> bool {
    spec.http.is_some() || spec.sql.is_some() || spec.bucket.is_some()
}

/// Whether an app can start before this source has any rows: it declares its columns, which is what
/// the app is checked against in their place, and has a `refresh_secs`, which is what will bring
/// them. See [`BoundSource::unread`](crate::BoundSource::unread).
pub fn starts_without_rows(spec: &SourceSpec) -> bool {
    !spec.column.is_empty() && spec.refresh_secs.is_some()
}

/// How often this source is read, in seconds: its `refresh_secs`, `0` being one second. `None` for
/// a source that is read once.
pub fn every_secs(spec: &SourceSpec) -> Option<u64> {
    spec.refresh_secs.map(|secs| secs.max(1))
}

/// A `[[source]]`, ready to be read the way an app reads it.
#[derive(Clone, Debug)]
pub struct SourceReader {
    source: Arc<dyn Source>,
    declared: Option<Declared>,
    order_by: Vec<String>,
}

/// A source's rows as an app holds them, and what was learned in reading them.
#[derive(Clone, Debug)]
pub struct Held {
    /// The source's version, asked for before its rows: never a version newer than they are.
    pub version: Version,
    /// The rows: folded, when they arrive as a feed of `changes`; the declared columns alone, in
    /// the declared order, when any are declared; sorted by `order_by`.
    pub frame: Arc<dyn Frame>,
    /// What the rows said of themselves in the read that brought them.
    pub label: Option<Label>,
    /// The columns the read had beyond the declared ones, which are not in
    /// [`Held::frame`]. Empty for a source that declares none.
    pub undeclared: Vec<String>,
}

/// Why a read brought no rows an app could hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// The source could not be read.
    Unread(SourceError),
    /// It was read, and its rows are not what the manifest says they are: a declared column is
    /// missing or of another type ([`SourceError::Refused`]), or `order_by` names one they do not
    /// have ([`SourceError::Misconfigured`]).
    NotHeld(SourceError),
    /// Its rows were read and it could not say which version it was at.
    NoVersion(SourceError),
}

impl ReadError {
    /// The error, whichever part of the read it was in.
    pub fn error(&self) -> &SourceError {
        match self {
            ReadError::Unread(error) | ReadError::NotHeld(error) | ReadError::NoVersion(error) => {
                error
            }
        }
    }
}

impl From<ReadError> for SourceError {
    fn from(error: ReadError) -> SourceError {
        match error {
            ReadError::Unread(error) | ReadError::NotHeld(error) | ReadError::NoVersion(error) => {
                error
            }
        }
    }
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error().fmt(f)
    }
}

impl std::error::Error for ReadError {}

impl SourceReader {
    /// A reader of the source `spec` describes, from where it says its rows are, its paths resolved
    /// against `base_dir`. Reads nothing yet.
    ///
    /// # Errors
    ///
    /// Everything [`compile`](crate::compile) finds wrong with a `[[source]]` before it reads one:
    /// a declaration or an `order_by` that cannot hold, a setting that cannot work, a kind of source
    /// this build was made without. And a `push` source, which has nowhere to be read from.
    pub fn new(spec: &SourceSpec, base_dir: &Path) -> Result<SourceReader, ManifestError> {
        SourceReader::over(spec, build_source(spec, base_dir)?)
    }

    /// A reader of `source` in place of what `spec` names, held to everything else `spec` says of
    /// its rows. `source` hands over the rows as the app sees them: where `spec` has `changes`,
    /// folded, as [`read_source`](crate::manifest::read_source) makes one.
    ///
    /// # Errors
    ///
    /// [`ManifestError::Source`] for a declaration or an `order_by` that cannot hold.
    pub fn over(spec: &SourceSpec, source: Arc<dyn Source>) -> Result<SourceReader, ManifestError> {
        let declared = declaration(spec)?;
        order_by_holds(spec, declared.as_ref())?;
        Ok(SourceReader {
            source,
            declared,
            order_by: spec.order_by.clone(),
        })
    }

    /// The source.
    pub fn source(&self) -> &Arc<dyn Source> {
        &self.source
    }

    /// The source's declared columns.
    pub fn declared(&self) -> Option<&Declared> {
        self.declared.as_ref()
    }

    /// Read the source.
    ///
    /// The version is asked BEFORE the rows. A source that moves between the two then has a
    /// version older than its rows, and the next check reads it once more than it needed to; asked
    /// after, it could have one newer than its rows, and every check would find nothing changed and
    /// leave them stale until the source next moved. A version that cannot be had is reported only
    /// once the load has had its say, so a source that is not there is still the load's to
    /// describe.
    ///
    /// # Errors
    ///
    /// [`ReadError`].
    pub fn read(&self) -> Result<Held, ReadError> {
        self.load_at(self.source.version())
    }

    /// [`SourceReader::read`], unless the source is still at the version `last`: `None` then, and
    /// its rows were not read.
    ///
    /// # Errors
    ///
    /// [`ReadError`]. A source that will not say its version is an error and is not loaded: to one
    /// that has been read before, that is an outage like any other.
    pub fn read_if_moved(&self, last: Version) -> Result<Option<Held>, ReadError> {
        let now = self.source.version().map_err(ReadError::Unread)?;
        if now.is_known() && now == last {
            return Ok(None);
        }
        self.load_at(Ok(now)).map(Some)
    }

    fn load_at(&self, version: Result<Version, SourceError>) -> Result<Held, ReadError> {
        // The reader fills the backend's arrays directly. Nothing here builds a representation for
        // it to convert, which is the whole point of the builder seam. Labelled in the same read:
        // what the rows say about themselves is theirs, never the answer to a second request that
        // might have found other rows.
        let Loaded { frame, label } = self
            .source
            .load_labelled(source_builder())
            .map_err(ReadError::Unread)?;
        // Held to its declaration before anything is checked against it, so an app's cells are
        // checked against the columns the source declares — the ones every later read will be held
        // to as well.
        let (frame, undeclared) = match &self.declared {
            None => (frame, Vec::new()),
            Some(declared) => {
                let conformed = declared.conform(frame).map_err(|reason| {
                    ReadError::NotHeld(SourceError::Refused {
                        source: self.source.describe(),
                        reason: format!("what it read is not what it declares: {reason}"),
                    })
                })?;
                (conformed.frame, conformed.undeclared)
            }
        };
        // Sorted after the declaration, so the key is one of the columns every later read is held
        // to, and before anything weighs the rows.
        let frame = crate::order::sorted(frame, &self.order_by).map_err(|reason| {
            ReadError::NotHeld(SourceError::Misconfigured {
                source: self.source.describe(),
                reason,
            })
        })?;
        Ok(Held {
            version: version.map_err(ReadError::NoVersion)?,
            frame,
            label,
            undeclared,
        })
    }
}

#[cfg(feature = "snapshots")]
pub use keyed::{published_source, source_key};

#[cfg(feature = "snapshots")]
mod keyed {
    use dagpane_connect::snapshot::{without_password, Published, PublishedSource, SourceKey};
    use serde_json::Value;

    use super::*;
    use crate::manifest::one_origin;

    /// The source `spec` describes, read from where it was published and not from its origin.
    ///
    /// Checked no further than that it names one origin: whether the rest can work is for the
    /// process that can reach the origin to find, and this one may have been built without the
    /// means to.
    ///
    /// # Errors
    ///
    /// [`ManifestError`] for a source that names no origin, or several.
    pub fn published_source(
        spec: &SourceSpec,
        published: &Published,
    ) -> Result<PublishedSource, ManifestError> {
        one_origin(spec)?;
        let source = published.source(&spec.name, source_key(spec)?);
        Ok(match spec.refresh_secs {
            Some(_) => source,
            None => source.read_once(),
        })
    }

    /// What `spec`'s rows are published under: a hash of everything about it that decides what they
    /// are.
    ///
    /// So one source in ten apps, whatever each calls it and however often each reads it, is read
    /// from its origin once; and a query that was edited is another source, so the replicas of a
    /// release and of the one before it never read each other's rows.
    ///
    /// It is the SHA-256 of the source as canonical JSON — the names the manifest gives its
    /// settings, sorted, with nothing between tokens and no setting that is not set — without its
    /// `name` and its `refresh_secs`, and with the password taken out of a `dsn`. A setting that a
    /// later release adds is therefore in no key until a manifest uses it. What a setting **holds**
    /// is what is hashed: an environment variable's name and not its value, so two environments
    /// that give one manifest different databases need a store each.
    ///
    /// # Errors
    ///
    /// [`ManifestError::Source`] for a path that is not text, which no manifest read from a file
    /// has.
    pub fn source_key(spec: &SourceSpec) -> Result<SourceKey, ManifestError> {
        Ok(SourceKey::of(&canonical(spec)?))
    }

    pub(super) fn canonical(spec: &SourceSpec) -> Result<String, ManifestError> {
        // Named one by one so that a field added to a source does not compile until somebody has
        // decided whether it changes the rows. Everything does unless it is left out here.
        let SourceSpec {
            // What the app calls it. Another app may call it something else.
            name,
            csv: _,
            file: _,
            http: _,
            sql: _,
            bucket: _,
            push: _,
            // How often it is read, and not what is.
            refresh_secs: _,
            column: _,
            order_by: _,
            changes: _,
        } = spec;
        let mut keyed = SourceSpec {
            refresh_secs: None,
            ..spec.clone()
        };
        if let Some(sql) = &mut keyed.sql {
            sql.dsn = sql.dsn.as_deref().map(without_password);
        }
        let mut json = serde_json::to_value(&keyed).map_err(|e| ManifestError::Source {
            name: name.clone(),
            reason: format!("it cannot be named in a store: {e}"),
        })?;
        if let Value::Object(fields) = &mut json {
            fields.remove("name");
        }
        let mut out = String::new();
        write(&json, &mut out);
        Ok(out)
    }

    /// `json` with its keys sorted and what is not set left out, which is null and nothing else: an
    /// empty list is one somebody wrote, and beside a `preset` of `changes` it turns off what the
    /// preset says. (Where empty and left out are the same thing, `SourceSpec` leaves the empty one
    /// out itself.) Sorted here, whatever order the map keeps: a crate elsewhere in a build may ask
    /// `serde_json` for the order written.
    fn write(json: &Value, out: &mut String) {
        match json {
            Value::Object(fields) => {
                let mut fields: Vec<_> = fields.iter().filter(|(_, v)| !v.is_null()).collect();
                fields.sort_by_key(|(name, _)| *name);
                out.push('{');
                for (i, (name, value)) in fields.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::from(name.as_str()).to_string());
                    out.push(':');
                    write(value, out);
                }
                out.push('}');
            }
            Value::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write(item, out);
                }
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }
}
