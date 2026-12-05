//! A source that is a file on this machine.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dagpane_core::frame::{Frame, FrameBuilder};
use dagpane_core::ColumnType;

use crate::error::SourceError;
use crate::version::{Version, VersionPart};
use crate::{csv, Loaded, Source};

/// What a file holds.
///
/// The roadmap's own finding was that the manifest had `csv: PathBuf` — "a hardcoded field, not
/// a format enum" — so extending it to Parquet meant changing the manifest type, the compiler
/// and the reader at once. This enum is what that turned into, and Parquet is its second
/// variant.
///
/// **Every variant exists in every build.** A build without the `parquet` feature still knows a
/// `.parquet` path is Parquet, and refuses it by naming the feature — see
/// [`FileFormat::is_compiled`] — rather than mistaking it for an unknown extension or, worse,
/// for CSV.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FileFormat {
    /// RFC 4180-shaped CSV with a header row. See [`crate::csv`] for exactly which shape.
    #[default]
    Csv,
    /// Apache Parquet, Snappy or zstd. See `crate::parquet` (the `parquet` feature) for what it
    /// maps and refuses.
    Parquet,
}

impl FileFormat {
    /// The format a path's extension implies.
    pub fn of_extension(path: &Path) -> Option<FileFormat> {
        FileFormat::of_name(path.extension()?.to_str()?)
    }

    /// The format a manifest names (`format = "parquet"`) or an extension implies.
    pub fn of_name(name: &str) -> Option<FileFormat> {
        match name.to_ascii_lowercase().as_str() {
            "csv" => Some(FileFormat::Csv),
            "parquet" => Some(FileFormat::Parquet),
            _ => None,
        }
    }

    /// Whether this build can read the format. CSV always; Parquet with the `parquet` feature.
    pub fn is_compiled(self) -> bool {
        match self {
            FileFormat::Csv => true,
            FileFormat::Parquet => cfg!(feature = "parquet"),
        }
    }

    /// Why this build cannot read the format, naming the feature to rebuild with. `None` when
    /// it can.
    pub fn not_compiled_reason(self) -> Option<String> {
        (!self.is_compiled()).then(|| {
            format!(
                "this build cannot read {self}: it was compiled without the `{self}` feature \
                 (`cargo build --features {self}`)"
            )
        })
    }
}

impl std::fmt::Display for FileFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            FileFormat::Csv => "csv",
            FileFormat::Parquet => "parquet",
        })
    }
}

/// A file on the machine the process is running on.
///
/// The path is **already resolved** when it gets here — against the manifest's own
/// directory, never the process's working directory. That resolution belongs to whoever read
/// the manifest and knows where it was; a source that resolved its own relative path would
/// behave differently depending on which directory somebody started the binary from, which
/// is the bug the rule exists to prevent.
#[derive(Clone, Debug)]
pub struct FileSource {
    path: PathBuf,
    format: FileFormat,
    /// Rows and bytes a Parquet file may hold. Ignored for CSV.
    max_rows: u64,
    max_bytes: u64,
    /// The columns of a Parquet file to read, in this order; every column when `None`.
    /// Ignored for CSV.
    columns: Option<Vec<String>>,
    /// What a CSV is told beyond its text. Ignored for Parquet.
    csv: csv::CsvOptions,
}

impl FileSource {
    /// A file in a known format.
    pub fn new(path: impl Into<PathBuf>, format: FileFormat) -> FileSource {
        FileSource {
            path: path.into(),
            format,
            max_rows: crate::DEFAULT_MAX_ROWS,
            max_bytes: crate::DEFAULT_MAX_BYTES,
            columns: None,
            csv: csv::CsvOptions::default(),
        }
    }

    /// Hold a Parquet file to these limits instead of [`crate::DEFAULT_MAX_ROWS`] and
    /// [`crate::DEFAULT_MAX_BYTES`]. A CSV is not bounded by them.
    pub fn with_limits(mut self, max_rows: u64, max_bytes: u64) -> FileSource {
        self.max_rows = max_rows;
        self.max_bytes = max_bytes;
        self
    }

    /// Read only these columns of a Parquet file, by the names the file gives them, in this
    /// order — the others are never read off disk, never decoded, and never a reason to refuse
    /// the file, and the byte limit holds the footer and these columns' chunks rather than the
    /// whole file. A name the file does not have is refused when the file is read. A CSV is
    /// read whole and ignores it.
    pub fn with_columns(mut self, columns: Vec<String>) -> FileSource {
        self.columns = Some(columns);
        self
    }

    /// Read these columns of a CSV as text whatever their values look like, each field as
    /// written: a column of zip codes keeps `01234` rather than becoming the integer `1234`.
    /// A Parquet file has its types in its footer and ignores it.
    pub fn with_text_columns(mut self, names: impl IntoIterator<Item = String>) -> FileSource {
        self.csv = self.csv.with_text_columns(names);
        self
    }

    /// A file whose format its extension names.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] when the extension names nothing this build reads. Not
    /// a guess and not a default: a `.parquet` silently read as CSV produces a column of
    /// binary garbage and a dashboard that looks broken for no stated reason.
    pub fn of_path(path: impl Into<PathBuf>) -> Result<FileSource, SourceError> {
        let path = path.into();
        match FileFormat::of_extension(&path) {
            Some(format) => Ok(FileSource::new(path, format)),
            None => Err(SourceError::Misconfigured {
                source: format!("file {}", path.display()),
                reason: "a file source reads `.csv` and `.parquet`; name the format explicitly \
                         if the extension is wrong"
                    .to_string(),
            }),
        }
    }

    /// The path, as resolved.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Which format it is read as.
    pub fn format(&self) -> FileFormat {
        self.format
    }

    fn unreachable(&self, e: std::io::Error) -> SourceError {
        SourceError::Unreachable {
            source: self.describe(),
            reason: e.to_string(),
        }
    }
}

impl Source for FileSource {
    fn at_path(&self, path: &Path) -> Option<Arc<dyn Source>> {
        Some(Arc::new(FileSource {
            path: path.to_path_buf(),
            ..self.clone()
        }))
    }

    /// A path is not a credential, so it is printed whole. A path that *is* sensitive — a
    /// home directory in a shared log — is the operator's own choice of where to put a file.
    fn describe(&self) -> String {
        format!("{} file {}", self.format, self.path.display())
    }

    fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
        match self.format {
            FileFormat::Csv => {
                // A CSV's types are decided by reading it, so this reads it. The trait promises
                // only that `schema` costs no more than a `load`, and for this implementation
                // it costs the same — which is worth saying here rather than leaving a caller
                // to discover it by timing one.
                let columns = csv::load_columns_with(&self.path, &self.csv)
                    .map_err(|e| self.read_error(e))?;
                Ok(columns
                    .iter()
                    .map(|c| (c.name.clone(), c.data.column_type()))
                    .collect())
            }
            // A Parquet file's types are in its footer, so this reads the footer — and makes
            // every refusal a load would make before decoding, so `dagpane check` reports it.
            FileFormat::Parquet => self.parquet_schema(),
        }
    }

    fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
        self.load_labelled(into).map(|loaded| loaded.frame)
    }

    /// The rows, and for a Parquet file a table Lakeleto wrote, the label its footer gives —
    /// the footer of the read the rows came from.
    fn load_labelled(&self, into: Box<dyn FrameBuilder>) -> Result<Loaded, SourceError> {
        match self.format {
            FileFormat::Csv => Ok(Loaded {
                frame: csv::load_into_with(&self.path, into, &self.csv)
                    .map_err(|e| self.read_error(e))?,
                label: None,
            }),
            FileFormat::Parquet => self.parquet_load(into),
        }
    }

    /// Modification time and length.
    ///
    /// The classic pair, and its failure mode is the one [`Version`] documents: a rewrite
    /// inside the filesystem's timestamp granularity that leaves the length identical. The
    /// nanosecond field is used where the filesystem provides one, which shrinks the window
    /// to something a human editor cannot hit and a program writing fixed-width records in a
    /// loop still can.
    fn version(&self) -> Result<Version, SourceError> {
        let meta = std::fs::metadata(&self.path).map_err(|e| self.unreachable(e))?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());

        Ok(Version::of(
            b'f',
            &[
                VersionPart::Num(meta.len()),
                match &modified {
                    // Nanoseconds since the epoch overflow a `u64` in the year 2554, which is
                    // long enough, and seconds alone would put the window back at a second.
                    Some(d) => VersionPart::Num(d.as_nanos().min(u64::MAX as u128) as u64),
                    // A filesystem with no modification time: the length alone is not a
                    // staleness check worth trusting, so the source says it cannot tell and
                    // every refresh reloads. Slow beats wrong.
                    None => VersionPart::Absent,
                },
            ],
        ))
    }
}

#[cfg(feature = "parquet")]
impl FileSource {
    fn limits(&self) -> crate::parquet::Limits {
        crate::parquet::Limits {
            max_rows: self.max_rows,
            max_bytes: self.max_bytes,
        }
    }

    fn parquet_schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
        crate::parquet::schema_file(&self.path, self.limits(), self.columns.as_deref())
            .map_err(|e| parquet_error(self.describe(), e))
    }

    fn parquet_load(&self, into: Box<dyn FrameBuilder>) -> Result<Loaded, SourceError> {
        let (frame, told) = crate::parquet::load_file_told(
            &self.path,
            self.limits(),
            self.columns.as_deref(),
            into,
        )
        .map_err(|e| parquet_error(self.describe(), e))?;
        let label =
            told.and_then(|p| crate::Label::from_footer(p.name.as_deref(), p.created_at_ms));
        Ok(Loaded { frame, label })
    }

    /// The `lakeleto.provenance` entry in this file's footer, if it is Parquet and has one.
    ///
    /// # Errors
    ///
    /// [`SourceError`] when the file cannot be opened or its footer read.
    pub fn provenance(&self) -> Result<Option<crate::parquet::Provenance>, SourceError> {
        if self.format != FileFormat::Parquet {
            return Ok(None);
        }
        crate::parquet::provenance_file(&self.path).map_err(|e| parquet_error(self.describe(), e))
    }
}

/// A missing or unreadable file is `Unreachable`, as for CSV; anything about its content —
/// a refusal by name, bytes that are not Parquet — is `Unreadable`.
#[cfg(feature = "parquet")]
pub(crate) fn parquet_error(source: String, e: crate::parquet::ParquetError) -> SourceError {
    match e {
        crate::parquet::ParquetError::Io(_) => SourceError::Unreachable {
            source,
            reason: e.to_string(),
        },
        _ => SourceError::Unreadable {
            source,
            reason: e.to_string(),
        },
    }
}

/// The same calls in a build without the feature: refused by name, never misread.
#[cfg(not(feature = "parquet"))]
impl FileSource {
    fn parquet_schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
        Err(self.not_compiled())
    }

    fn parquet_load(&self, _into: Box<dyn FrameBuilder>) -> Result<Loaded, SourceError> {
        Err(self.not_compiled())
    }

    fn not_compiled(&self) -> SourceError {
        SourceError::Misconfigured {
            source: self.describe(),
            reason: FileFormat::Parquet
                .not_compiled_reason()
                .unwrap_or_default(),
        }
    }
}

impl FileSource {
    fn read_error(&self, e: csv::CsvError) -> SourceError {
        // A missing or unreadable file is `Unreachable` — a retry may find it, and a
        // scheduler that gives up on a file that is being rewritten is worse than one that
        // waits. Anything else the reader complains about is the file's own content.
        match &e {
            csv::CsvError::Io(_) => SourceError::Unreachable {
                source: self.describe(),
                reason: e.to_string(),
            },
            _ => SourceError::Unreadable {
                source: self.describe(),
                reason: e.to_string(),
            },
        }
    }
}
