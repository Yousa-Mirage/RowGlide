//! Character-encoding detection and UTF-8 conversion for CSV, TSV and JSON Lines text files.
//!
//! The query engine reads only UTF-8 text. Files in other encodings are converted once,
//! when opened or reloaded, into a UTF-8 copy in a leased temporary directory that every
//! later scan reads; the copy counts toward the application's temporary disk quota and
//! is removed when its last owner drops it. UTF-8 files are
//! read in place. `.gz` and `.zst` inputs are decompressed here only when they need
//! converting; the copy is always uncompressed.

use crate::{
    FileProblem, LimitError, QueryError, SourceFormat, TextEncoding,
    temporary::{self, DiskQuota},
};
use encoding_rs::{CoderResult, Encoding};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

#[cfg(test)]
mod tests;

/// Bytes read per step while detecting or converting; cancellation is checked between
/// steps.
const CHUNK_BYTES: usize = 256 * 1024;

/// Decompressed bytes inspected to detect the encoding of a file too large to inspect
/// in full; see `Detection::Sample`.
pub(crate) const SAMPLE_BYTES: usize = 4 * 1024 * 1024;

/// How much of a file encoding detection reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Detection {
    /// Only the first `SAMPLE_BYTES` decompressed bytes, so opening large files stays
    /// fast. Bytes beyond the sample that are not valid UTF-8 surface later as a
    /// `FileProblem::NotUtf8` scan failure.
    Sample,
    /// Every byte of the file.
    Whole,
}

/// Open the decompressed byte stream of a text file, chosen by file name like the
/// engine's reader: `.gz` (any number of members) and `.zst` (any number of frames) are
/// decompressed, other files are read as they are. Opening failures are classified like
/// other path failures.
fn open(path: &Path) -> Result<Box<dyn BufRead>, QueryError> {
    let file = File::open(path).map_err(open_problem)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let reader: Box<dyn Read> = if name.ends_with(".gz") {
        Box::new(flate2::read::MultiGzDecoder::new(BufReader::new(file)))
    } else if name.ends_with(".zst") {
        Box::new(Zstd::new(BufReader::new(file)))
    } else {
        return Ok(Box::new(BufReader::with_capacity(CHUNK_BYTES, file)));
    };
    Ok(Box::new(BufReader::with_capacity(CHUNK_BYTES, reader)))
}

/// Classify a failure to open the source file; kinds other than missing or denied
/// stay `Io`.
fn open_problem(error: io::Error) -> QueryError {
    let problem = match error.kind() {
        io::ErrorKind::NotFound => FileProblem::NotFound,
        io::ErrorKind::PermissionDenied => FileProblem::PermissionDenied,
        _ => return QueryError::Io(error),
    };
    QueryError::Unreadable {
        problem,
        source: Box::new(error),
    }
}

/// Classify a failure while reading the decompressed stream of `path`: for compressed
/// files, malformed or truncated data is `FileProblem::CorruptCompression`; anything
/// else stays `Io`.
fn read_problem(path: &Path, error: io::Error) -> QueryError {
    let damaged = matches!(
        error.kind(),
        io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput | io::ErrorKind::UnexpectedEof
    ) || error.kind() == io::ErrorKind::Other;
    if damaged && SourceFormat::is_compressed(path) {
        QueryError::Unreadable {
            problem: FileProblem::CorruptCompression,
            source: Box::new(error),
        }
    } else {
        QueryError::Io(error)
    }
}

/// Read the next chunk of `reader`, retrying interruptions; an empty slice means end
/// of stream. The chunk stays in the reader's buffer until `consume` is called.
fn fill<'a>(reader: &'a mut dyn BufRead, path: &Path) -> Result<&'a [u8], QueryError> {
    loop {
        match reader.fill_buf() {
            Ok(_) => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(read_problem(path, error)),
        }
    }
    // The chunk is buffered now, so this returns it without reading again.
    reader.fill_buf().map_err(|error| read_problem(path, error))
}

/// Valid multi-byte UTF-8 sequences needed per invalid one for text with invalid bytes
/// to still count as UTF-8 (with the invalid bytes replaced). Text in legacy multi-byte
/// encodings such as GBK forms valid UTF-8 sequences only by chance, at well under one
/// per invalid sequence.
const MOSTLY_UTF8: u64 = 4;

/// Feed the decompressed bytes `detection` covers to `visit`, chunk by chunk.
///
/// Stops early when `visit` returns `false`. Returns whether the whole stream was read
/// (rather than a sample or an early stop). Blocking; checks `cancel` between chunks.
fn read_prefix(
    path: &Path,
    detection: Detection,
    cancel: &crate::Cancellation,
    mut visit: impl FnMut(&[u8]) -> bool,
) -> Result<bool, QueryError> {
    let mut reader = open(path)?;
    let mut read = 0usize;
    loop {
        cancel.check()?;
        let chunk = fill(reader.as_mut(), path)?;
        if chunk.is_empty() {
            return Ok(true);
        }
        let chunk = match detection {
            Detection::Sample => &chunk[..chunk.len().min(SAMPLE_BYTES - read)],
            Detection::Whole => chunk,
        };
        let length = chunk.len();
        let more = visit(chunk);
        read += length;
        reader.consume(length);
        if !more || (detection == Detection::Sample && read >= SAMPLE_BYTES) {
            return Ok(false);
        }
    }
}

/// Encoding found by `detect`, and whether the file can be read without conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Detected {
    /// Encoding to decode the file from.
    pub(crate) encoding: TextEncoding,
    /// UTF-8 whose inspected bytes are all valid, so the engine can read the file in
    /// place. `false` for every other encoding and for UTF-8 with invalid bytes, which
    /// must be converted (invalid bytes become U+FFFD).
    pub(crate) in_place: bool,
    /// The whole decompressed stream was read and, after any byte-order mark, holds
    /// only ASCII whitespace (and NUL bytes, for UTF-16), so it has no header or rows.
    /// Always `false` when only a sample was read.
    pub(crate) blank: bool,
}

/// Detect the encoding of a delimited file from its decompressed bytes.
///
/// A UTF-16 byte-order mark decides at once. Otherwise text that is valid UTF-8
/// throughout the inspected bytes, including pure ASCII, is UTF-8 read in place; a
/// multi-byte sequence cut off by the sample limit does not count as invalid. Text with
/// a UTF-8 byte-order mark, or with at least `MOSTLY_UTF8` valid multi-byte sequences
/// per invalid one, is UTF-8 that needs converting. Anything else is guessed from byte
/// statistics by `chardetng`, which favors the legacy encoding common for the language
/// the text appears to be in (for example GBK for Simplified Chinese). Also reports
/// whether the file is blank (see `Detected::blank`); UTF-16 files are read only until
/// their first non-blank byte. Blocking; checks `cancel` between chunks.
pub(crate) fn detect(
    path: &Path,
    detection: Detection,
    cancel: &crate::Cancellation,
) -> Result<Detected, QueryError> {
    let mut validator = Utf8Validator::default();
    // Local files cannot run scripts, so ISO-2022-JP stays a candidate as in chardetng 0.1.
    let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Allow);
    let mut first = true;
    let mut bom = None;
    let mut content = false;
    let complete = read_prefix(path, detection, cancel, |chunk| {
        let mut text = chunk;
        if std::mem::take(&mut first) {
            let found = Encoding::for_bom(chunk);
            bom = found.map(|(encoding, _)| encoding);
            text = &chunk[found.map_or(0, |(_, length)| length)..];
        }
        let utf16 = bom.is_some_and(|encoding| encoding != encoding_rs::UTF_8);
        content |= text
            .iter()
            .any(|byte| !(byte.is_ascii_whitespace() || (utf16 && *byte == 0)));
        if utf16 {
            return !content;
        }
        validator.feed(chunk);
        // `last` is never passed: the end of the stream is only known after this call.
        detector.feed(chunk, false);
        true
    })?;
    if let Some(encoding) = bom.filter(|encoding| *encoding != encoding_rs::UTF_8) {
        return Ok(Detected {
            encoding: TextEncoding::new(encoding),
            in_place: false,
            blank: complete && !content,
        });
    }
    let blank = complete && !content;
    if validator.valid(complete) {
        return Ok(Detected {
            encoding: TextEncoding::UTF_8,
            in_place: true,
            blank,
        });
    }
    let encoding = if bom.is_some() || validator.mostly_valid() {
        TextEncoding::UTF_8
    } else {
        TextEncoding::new(detector.guess(None, chardetng::Utf8Detection::Deny))
    };
    Ok(Detected {
        encoding,
        in_place: false,
        blank,
    })
}

/// Incremental UTF-8 validation over a byte stream split at arbitrary points, counting
/// valid multi-byte and invalid sequences.
#[derive(Default)]
struct Utf8Validator {
    /// Start of a multi-byte sequence cut off at the end of the last chunk (at most
    /// three bytes); completed or rejected by the next chunk.
    pending: Vec<u8>,
    /// Valid multi-byte sequences seen.
    sequences: u64,
    /// Invalid sequences seen; each is skipped and validation resumes after it.
    invalid: u64,
}

impl Utf8Validator {
    /// Validate the next `chunk`, continuing a sequence cut off by the previous one.
    fn feed(&mut self, chunk: &[u8]) {
        if self.pending.is_empty() {
            self.scan(chunk);
        } else {
            let mut joined = std::mem::take(&mut self.pending);
            joined.extend_from_slice(chunk);
            self.scan(&joined);
        }
    }

    /// Count the sequences of `bytes`, keeping a cut-off trailing sequence as pending.
    fn scan(&mut self, mut bytes: &[u8]) {
        /// Count multi-byte sequences in valid UTF-8 by their leading bytes.
        fn leads(bytes: &[u8]) -> u64 {
            bytes.iter().filter(|byte| **byte >= 0xC0).count() as u64
        }
        loop {
            match std::str::from_utf8(bytes) {
                Ok(text) => {
                    self.sequences += leads(text.as_bytes());
                    return;
                }
                Err(error) => {
                    let (valid, rest) = bytes.split_at(error.valid_up_to());
                    self.sequences += leads(valid);
                    match error.error_len() {
                        None => {
                            self.pending = rest.to_vec();
                            return;
                        }
                        Some(length) => {
                            self.invalid += 1;
                            bytes = &rest[length..];
                        }
                    }
                }
            }
        }
    }

    /// Whether every byte fed so far is valid UTF-8. When `complete`, the stream has
    /// ended, so a cut-off trailing sequence is invalid; otherwise it is assumed to
    /// continue beyond the inspected bytes.
    fn valid(&self, complete: bool) -> bool {
        self.invalid == 0 && (!complete || self.pending.is_empty())
    }

    /// Whether the text is UTF-8 with occasional invalid bytes rather than another
    /// encoding: at least `MOSTLY_UTF8` valid multi-byte sequences per invalid one.
    fn mostly_valid(&self) -> bool {
        self.sequences > 0 && self.sequences >= MOSTLY_UTF8 * self.invalid
    }
}

/// UTF-8 copy of a delimited file, owned through its leased temporary directory.
///
/// Dropping the last owner removes the copy off the caller's thread; scans hold an
/// owner while they read it.
pub(crate) struct Copy {
    /// Plain (uncompressed) UTF-8 text with the original's lines and fields.
    path: PathBuf,
    /// Whether some input bytes were invalid in the source encoding and became U+FFFD.
    lossy: bool,
    /// Leased directory holding the copy; removal waits for this owner.
    _directory: temporary::Directory,
}

impl Copy {
    /// Path of the UTF-8 copy for the engine to read.
    pub(crate) fn path(&self) -> &PathBuf {
        &self.path
    }

    /// Whether some bytes were invalid in the source encoding and became U+FFFD.
    pub(crate) fn lossy(&self) -> bool {
        self.lossy
    }
}

impl std::fmt::Debug for Copy {
    /// Show the copy's path and lossiness; the directory lease is omitted.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Copy")
            .field("path", &self.path)
            .field("lossy", &self.lossy)
            .finish()
    }
}

/// Convert the decompressed bytes of `path` from `encoding` into a new UTF-8 copy.
///
/// A byte-order mark of `encoding` is dropped. Malformed sequences become U+FFFD and
/// mark the copy lossy rather than failing, so a slightly damaged file still opens.
/// The copy is written in a fresh leased temporary directory and named `decoded.csv`,
/// whose uncompressed extension keeps the engine from decompressing it again; it grows
/// with the decoded text (up to about 1.5 times the input for Chinese text).
///
/// Every write is charged to `quota` first (see `CopyWriter`), so the copy shares the
/// application's temporary disk budget with SQL result files; the charge is refunded
/// only after the copy's directory has been removed. A copy that would exceed the
/// quota fails with `LimitError::TextCopyDisk`. Blocking; checks `cancel` between
/// chunks. Read failures are classified like opening; write failures, such as a full
/// disk, are `QueryError::TextCopy`. A failed or cancelled conversion removes its
/// partial copy in the background, then refunds its charge.
pub(crate) fn convert(
    path: &Path,
    encoding: TextEncoding,
    quota: &DiskQuota,
    cancel: &crate::Cancellation,
) -> Result<Copy, QueryError> {
    let mut reader = open(path)?;
    let mut directory = temporary::Directory::create()?;
    let charged = Arc::new(AtomicU64::new(0));
    let refund = charged.clone();
    let cleanup_quota = quota.clone();
    directory.on_cleanup(move || cleanup_quota.release(refund.load(Ordering::Acquire)));
    let target = directory.path().join("decoded.csv");
    let mut writer = CopyWriter {
        file: File::create_new(&target).map_err(QueryError::TextCopy)?,
        buffer: Vec::with_capacity(CHUNK_BYTES * 4 + 16),
        quota,
        charged: &charged,
    };
    let mut decoder = encoding.encoding().new_decoder_with_bom_removal();
    let mut output = vec![0u8; CHUNK_BYTES * 3 + 16];
    let mut lossy = false;
    loop {
        cancel.check()?;
        let chunk = fill(reader.as_mut(), path)?;
        let last = chunk.is_empty();
        let mut input = chunk;
        loop {
            let (result, read, written, replaced) =
                decoder.decode_to_utf8(input, &mut output, last);
            lossy |= replaced;
            writer.push(&output[..written])?;
            input = &input[read..];
            if result == CoderResult::InputEmpty {
                break;
            }
        }
        let length = chunk.len();
        reader.consume(length);
        if last {
            break;
        }
    }
    writer.finish()?;
    Ok(Copy {
        path: target,
        lossy,
        _directory: directory,
    })
}

/// Buffered writer of a UTF-8 copy that charges the shared disk quota before each
/// write to the file.
struct CopyWriter<'a> {
    /// The copy being written.
    file: File,
    /// Decoded bytes not yet written; written once `CHUNK_BYTES` accumulate.
    buffer: Vec<u8>,
    /// Application-wide temporary disk budget.
    quota: &'a DiskQuota,
    /// Bytes charged for this copy, refunded by the directory's cleanup callback.
    charged: &'a AtomicU64,
}

impl CopyWriter<'_> {
    /// Append decoded bytes, writing the buffer once it holds `CHUNK_BYTES`.
    fn push(&mut self, bytes: &[u8]) -> Result<(), QueryError> {
        self.buffer.extend_from_slice(bytes);
        if self.buffer.len() >= CHUNK_BYTES {
            self.write()?;
        }
        Ok(())
    }

    /// Charge the buffered bytes to the quota and write them to the file.
    ///
    /// Fails with `LimitError::TextCopyDisk`, writing nothing, when the quota has no
    /// room. The charge is taken in full before writing, so a write that fails partway
    /// stays charged until the copy is removed.
    fn write(&mut self) -> Result<(), QueryError> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let length = self.buffer.len() as u64;
        if !self.quota.reserve(length) {
            return Err(LimitError::TextCopyDisk.into());
        }
        self.charged.fetch_add(length, Ordering::AcqRel);
        let written = self.file.write_all(&self.buffer);
        self.buffer.clear();
        written.map_err(QueryError::TextCopy)
    }

    /// Write what remains and flush the copy to disk.
    fn finish(mut self) -> Result<(), QueryError> {
        self.write()?;
        self.file.sync_all().map_err(QueryError::TextCopy)
    }
}

/// Decompressor for every frame of a zstd stream, skipping skippable frames.
///
/// `ruzstd`'s frame decoder handles one frame at a time, so it is started again at
/// each frame boundary until the input ends.
struct Zstd<R: BufRead> {
    /// Compressed input, positioned after the data the decoder has consumed.
    input: R,
    /// Reusable frame decoder holding the active frame's window and decoded bytes.
    decoder: ruzstd::decoding::FrameDecoder,
    /// Whether `decoder` holds a frame that may still yield bytes.
    active: bool,
}

impl<R: BufRead> Zstd<R> {
    /// Start decompressing `input` at its first frame.
    fn new(input: R) -> Self {
        Self {
            input,
            decoder: ruzstd::decoding::FrameDecoder::new(),
            active: false,
        }
    }
}

impl<R: BufRead> Read for Zstd<R> {
    /// Fill `buffer` from the active frame, moving on to the next frame when one ends.
    /// Returns 0 only at the end of the input; malformed or truncated frames are
    /// `InvalidData`.
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        use ruzstd::decoding::{
            BlockDecodingStrategy,
            errors::{FrameDecoderError, ReadFrameHeaderError},
        };
        /// Report a decoder failure as malformed input.
        fn invalid(error: impl std::error::Error + Send + Sync + 'static) -> io::Error {
            io::Error::new(io::ErrorKind::InvalidData, error)
        }
        if buffer.is_empty() {
            return Ok(0);
        }
        loop {
            if self.active {
                // Decode until enough bytes are collectable or the frame ends.
                while self.decoder.can_collect() < buffer.len() && !self.decoder.is_finished() {
                    let wanted = buffer.len() - self.decoder.can_collect();
                    self.decoder
                        .decode_blocks(&mut self.input, BlockDecodingStrategy::UptoBytes(wanted))
                        .map_err(invalid)?;
                }
                let read = self.decoder.read(buffer)?;
                if read > 0 {
                    return Ok(read);
                }
                self.active = false;
            }
            if self.input.fill_buf()?.is_empty() {
                return Ok(0);
            }
            match self.decoder.init(&mut self.input) {
                Ok(()) => self.active = true,
                // The header was read; its payload follows and is skipped.
                Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame {
                    length,
                    ..
                })) => {
                    let skipped = io::copy(
                        &mut (&mut self.input).take(u64::from(length)),
                        &mut io::sink(),
                    )?;
                    if skipped < u64::from(length) {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                }
                Err(error) => return Err(invalid(error)),
            }
        }
    }
}
