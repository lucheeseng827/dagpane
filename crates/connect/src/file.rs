//! A source that is a file on this machine.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dagpane_core::frame::{Frame, FrameBuilder};
use dagpane_core::ColumnType;

use crate::csv::CsvDialect;
use crate::decode::{decode, Codec};
use crate::error::SourceError;
use crate::read::{Part, TextRead};
use crate::version::{Version, VersionPart};
use crate::{Loaded, Source};

/// What a file holds.
///
/// The roadmap's own finding was that the manifest had `csv: PathBuf` — "a hardcoded field, not
/// a format enum" — so extending it to Parquet meant changing the manifest type, the compiler
/// and the reader at once. This enum is what that turned into, and Parquet was its second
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
    /// Objects as rows: an array of them, one a line, back to back, or one alone. See
    /// [`crate::json`] for what becomes a column.
    Json,
    /// Apache Parquet, Snappy or zstd. See `crate::parquet` (the `parquet` feature) for what it
    /// maps and refuses.
    Parquet,
}

/// The extensions a compressed text's own extension may be followed by. What says a file is
/// compressed is its first bytes; these only let `sales.csv.gz` say it is a CSV.
const COMPRESSED: [&str; 4] = ["gz", "gzip", "zst", "zstd"];

impl FileFormat {
    /// The names a manifest may give a format, as an error lists them.
    pub const NAMES: &'static str = "json (or ndjson, jsonl), csv and parquet";

    /// The extensions a format is told by, as an error lists them.
    pub const EXTENSIONS: &'static str =
        "`.csv`, `.tsv`, `.json`, `.ndjson`, `.jsonl` (each also `.gz` or `.zst`) and `.parquet`";

    /// The format a path's extension implies: `sales.csv`, `sales.csv.gz`, `events.ndjson.zst`,
    /// `sales.parquet`.
    ///
    /// A compression's extension counts only after a text format's. `sales.parquet.gz` is not a
    /// Parquet file a reader can open, whose compression is inside it, and `sales.gz` does not say
    /// what it holds.
    pub fn of_extension(path: &Path) -> Option<FileFormat> {
        let extension = path.extension()?.to_str()?;
        if COMPRESSED.iter().any(|c| extension.eq_ignore_ascii_case(c)) {
            let inner = Path::new(path.file_stem()?).extension()?.to_str()?;
            return FileFormat::of_plain_extension(inner).filter(|f| f.is_text());
        }
        FileFormat::of_plain_extension(extension)
    }

    fn of_plain_extension(extension: &str) -> Option<FileFormat> {
        // Not a name for a format, because it says one thing more than that this is a CSV.
        match extension.eq_ignore_ascii_case("tsv") {
            true => Some(FileFormat::Csv),
            false => FileFormat::of_name(extension),
        }
    }

    /// The format a manifest names (`format = "parquet"`) or an extension implies.
    pub fn of_name(name: &str) -> Option<FileFormat> {
        match name.to_ascii_lowercase().as_str() {
            "csv" => Some(FileFormat::Csv),
            "json" | "ndjson" | "jsonl" => Some(FileFormat::Json),
            "parquet" => Some(FileFormat::Parquet),
            _ => None,
        }
    }

    /// Whether the format is text, which may be compressed as a whole and which an in-memory
    /// source can hold. Parquet is binary, and compresses its own pages.
    pub fn is_text(self) -> bool {
        self != FileFormat::Parquet
    }

    /// Whether this build can read the format. CSV and JSON always; Parquet with the `parquet`
    /// feature.
    pub fn is_compiled(self) -> bool {
        match self {
            FileFormat::Csv | FileFormat::Json => true,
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
            FileFormat::Json => "json",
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
    /// The columns of a Parquet file to read, in this order; every column when `None`.
    /// Ignored for text.
    columns: Option<Vec<String>>,
    /// What a text file is told beyond its text, and the limits every format is held to.
    read: TextRead,
}

impl FileSource {
    /// A file in a known format.
    pub fn new(path: impl Into<PathBuf>, format: FileFormat) -> FileSource {
        FileSource {
            path: path.into(),
            format,
            columns: None,
            read: TextRead::default(),
        }
    }

    /// Hold the file to these limits: [`FileSource::with_max_rows`] and
    /// [`FileSource::with_max_bytes`].
    pub fn with_limits(self, max_rows: u64, max_bytes: u64) -> FileSource {
        self.with_max_rows(max_rows).with_max_bytes(max_bytes)
    }

    /// Refuse a file of more rows than this. Without it the limit is
    /// [`crate::DEFAULT_MAX_ROWS`] — except for a CSV that is not compressed, which is then read
    /// however long it is.
    pub fn with_max_rows(mut self, max_rows: u64) -> FileSource {
        self.read.max_rows = Some(max_rows);
        self
    }

    /// Refuse a file of more bytes than this. Counted for Parquet as `crate::parquet` says; for
    /// text, once decompressed, and — except for a CSV that is not compressed — also as what its
    /// rows hold in memory. Without it the limit is [`crate::DEFAULT_MAX_BYTES`], and again a CSV
    /// that is not compressed is read whatever its size.
    pub fn with_max_bytes(mut self, max_bytes: u64) -> FileSource {
        self.read.max_bytes = Some(max_bytes);
        self
    }

    /// Read only these columns of a Parquet file, by the names the file gives them, in this
    /// order — the others are never read off disk, never decoded, and never a reason to refuse
    /// the file, and the byte limit holds the footer and these columns' chunks rather than the
    /// whole file. A name the file does not have is refused when the file is read. A text file is
    /// read whole and ignores it.
    pub fn with_columns(mut self, columns: Vec<String>) -> FileSource {
        self.columns = Some(columns);
        self
    }

    /// Read these columns of a text file as text whatever their values look like, each as
    /// written: a column of zip codes keeps `01234` rather than becoming the integer `1234`, and
    /// an object in a JSON row is one column of its JSON rather than a column for each of its
    /// keys. A Parquet file has its types in its footer and ignores it.
    pub fn with_text_columns(mut self, names: impl IntoIterator<Item = String>) -> FileSource {
        self.read.text.extend(names);
        self
    }

    /// The columns this file is declared to have. They are the shape of a JSON file that holds no
    /// rows, which would otherwise be refused: unlike a CSV it has no header to say what its
    /// columns would be. Every other file says so itself, and ignores this.
    pub fn with_declared_columns(mut self, columns: Vec<(String, ColumnType)>) -> FileSource {
        self.read.declared = columns;
        self
    }

    /// Where the rows are inside each JSON document: the names of the fields that lead to them,
    /// with dots between — `data.items`. They are the objects of the array there, or the one
    /// object.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a path that is not names with dots between, and for a
    /// file that is not JSON.
    pub fn with_records(mut self, path: impl Into<String>) -> Result<FileSource, SourceError> {
        self.read
            .set_records(path.into())
            .and_then(|()| self.read.check(self.format))
            .map_err(|e| e.of(self.describe()))?;
        Ok(self)
    }

    /// Read a CSV written with something other than commas between its fields, or commas in its
    /// numbers. A `.tsv` needs no telling that it has tabs.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a format that is not CSV.
    pub fn with_dialect(mut self, dialect: CsvDialect) -> Result<FileSource, SourceError> {
        self.read.dialect = dialect;
        self.read
            .check(self.format)
            .map_err(|e| e.of(self.describe()))?;
        Ok(self)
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
                reason: format!(
                    "a file source reads {}; name the format explicitly if the extension is wrong",
                    FileFormat::EXTENSIONS
                ),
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

    /// This source over another file, of `format`: how a folder reads each of its own. The limits
    /// are named, so that a folder of plain CSVs is held to them however many of them it has.
    pub(crate) fn for_file(&self, path: &Path, format: FileFormat) -> FileSource {
        let (max_rows, max_bytes) = self.read.limits();
        FileSource {
            path: path.to_path_buf(),
            format,
            ..self.clone()
        }
        .with_limits(max_rows, max_bytes)
    }

    /// The rows and the bytes [`FileSource::for_file`] holds a file to.
    pub(crate) fn limits_held_to(&self) -> (u64, u64) {
        self.read.limits()
    }

    /// What a text is read with, under those limits.
    pub(crate) fn text_read(&self) -> TextRead {
        let (max_rows, max_bytes) = self.read.limits();
        TextRead {
            max_rows: Some(max_rows),
            max_bytes: Some(max_bytes),
            ..self.read.clone()
        }
    }

    fn file_name(&self) -> std::borrow::Cow<'_, str> {
        self.path.to_string_lossy()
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
            // A Parquet file's types are in its footer, so this reads the footer — and makes
            // every refusal a load would make before decoding, so `dagpane check` reports it.
            FileFormat::Parquet => self.parquet_schema(),
            // A text file's types are decided by reading it, so this reads it. The trait promises
            // only that `schema` costs no more than a `load`, and for this implementation it
            // costs the first of a load's two passes — which is worth saying here rather than
            // leaving a caller to discover it by timing one.
            format => self
                .read
                .schema(format, &Part::only(&self.file_name(), &self.bytes()?))
                .map_err(|e| e.of(self.describe())),
        }
    }

    fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
        self.load_labelled(into).map(|loaded| loaded.frame)
    }

    /// The rows, and for a Parquet file a table Lakeleto wrote, the label its footer gives —
    /// the footer of the read the rows came from.
    fn load_labelled(&self, into: Box<dyn FrameBuilder>) -> Result<Loaded, SourceError> {
        match self.format {
            FileFormat::Parquet => self.parquet_load(into),
            format => Ok(Loaded {
                frame: self
                    .read
                    .load(format, &Part::only(&self.file_name(), &self.bytes()?), into)
                    .map_err(|e| e.of(self.describe()))?,
                label: None,
            }),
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
        let (max_rows, max_bytes) = self.read.limits();
        crate::parquet::Limits {
            max_rows,
            max_bytes,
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
    /// A text file's bytes, as they are on disk: no more of them than its limit when it has one.
    ///
    /// A missing or unreadable file is `Unreachable` — a retry may find it, and a scheduler that
    /// gives up on a file that is being rewritten is worse than one that waits. Anything else
    /// that is wrong with it is the file's own content.
    pub(crate) fn bytes(&self) -> Result<Vec<u8>, SourceError> {
        let unreachable = |e: std::io::Error| SourceError::Unreachable {
            source: self.describe(),
            reason: format!("{}: {e}", self.path.display()),
        };
        let mut file = std::fs::File::open(&self.path).map_err(unreachable)?;
        let mut bytes = Vec::new();
        (&mut file)
            .take(Codec::MAGIC as u64)
            .read_to_end(&mut bytes)
            .map_err(unreachable)?;
        let Some(most) = self.read.most(self.format, &bytes) else {
            file.read_to_end(&mut bytes).map_err(unreachable)?;
            return Ok(bytes);
        };
        let over = |len: u64| SourceError::Unreadable {
            source: self.describe(),
            reason: format!("the file is {len} bytes, over this source's limit of {most} bytes"),
        };
        let len = file.metadata().map_err(unreachable)?.len();
        if len > most {
            return Err(over(len));
        }
        // The length is the file system's word, and the file may be growing.
        let rest = most.saturating_add(1).saturating_sub(bytes.len() as u64);
        file.take(rest)
            .read_to_end(&mut bytes)
            .map_err(unreachable)?;
        if bytes.len() as u64 > most {
            return Err(over(bytes.len() as u64));
        }
        Ok(bytes)
    }

    /// The file as text — decompressed, and without a byte-order mark — held to the limits a
    /// load would hold it to. For a caller that hands the text on rather than reading its rows,
    /// as `dagpane export` does.
    ///
    /// # Errors
    ///
    /// [`SourceError`] for a file that cannot be read or is not text, and for a Parquet file,
    /// which is never text.
    pub fn text(&self) -> Result<String, SourceError> {
        if !self.format.is_text() {
            return Err(SourceError::Misconfigured {
                source: self.describe(),
                reason: "a Parquet file is not text".to_string(),
            });
        }
        let bytes = self.bytes()?;
        decode(&bytes, self.format, self.read.most(self.format, &bytes))
            .map(|text| text.into_owned())
            .map_err(|e| e.of(self.describe()))
    }
}
