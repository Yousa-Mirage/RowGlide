//! Encoding detection, UTF-8 validation and conversion of plain and compressed files.

use super::{Detected, Detection, SAMPLE_BYTES, Utf8Validator, convert, detect};
use crate::{Cancellation, DiskQuota, FileProblem, LimitError, QueryError, TextEncoding};
use std::{io::Write, path::PathBuf};

/// Simplified Chinese table text, long enough for statistical detection.
const CHINESE: &str = "名字,城市,数量,备注\n张三,北京,1,今天天气很好\n李四,上海,2,我们一起去公园散步\n\
王五,广州,3,这个价格比较合理\n赵六,深圳,4,请在周末之前完成报告\n";

/// Japanese table text for Shift_JIS detection.
const JAPANESE: &str = "名前,都市,数量,備考\n田中,東京,1,今日はとても良い天気です\n\
鈴木,大阪,2,週末までに報告書を完成させてください\n佐藤,京都,3,この値段はちょうどいいと思います\n";

/// Korean table text for EUC-KR detection.
const KOREAN: &str = "이름,도시,수량,비고\n김철수,서울,1,오늘은 날씨가 아주 좋습니다\n\
이영희,부산,2,주말까지 보고서를 완성해 주세요\n박민수,인천,3,이 가격은 꽤 합리적입니다\n";

/// Western European text for windows-1252 detection.
const WESTERN: &str = "nom,ville,remarque\nRené,Montréal,très élégant café\n\
Zoë,Málaga,señor año pequeño\nFrançois,Genève,déjà vu à côté\n";

/// Write `bytes` to `name` in a fresh temporary directory, returning both.
fn file(name: &str, bytes: &[u8]) -> Result<(tempfile::TempDir, PathBuf), std::io::Error> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join(name);
    std::fs::write(&path, bytes)?;
    Ok((directory, path))
}

/// Encode `text` in the encoding named `label`. UTF-16 is built by hand, since the
/// Encoding Standard encodes UTF-16 labels as UTF-8.
fn encode(text: &str, label: &str) -> Result<Vec<u8>, QueryError> {
    match label {
        "utf-16le" => return Ok(text.encode_utf16().flat_map(u16::to_le_bytes).collect()),
        "utf-16be" => return Ok(text.encode_utf16().flat_map(u16::to_be_bytes).collect()),
        _ => {}
    }
    let encoding = TextEncoding::for_label(label)
        .ok_or_else(|| QueryError::internal(format!("unknown encoding {label}")))?;
    let (bytes, _, unmappable) = encoding.encoding().encode(text);
    assert!(!unmappable, "{label} cannot encode the fixture");
    Ok(bytes.into_owned())
}

/// Detect the encoding of an uncompressed fixture holding `bytes`.
fn detected(bytes: &[u8], detection: Detection) -> Result<Detected, QueryError> {
    let (_directory, path) = file("data.csv", bytes)?;
    detect(&path, detection, &Cancellation::default())
}

/// Shorthand for an expected detection result of a file with text.
fn expect(label: &str, in_place: bool) -> Result<Detected, QueryError> {
    Ok(Detected {
        encoding: TextEncoding::for_label(label)
            .ok_or_else(|| QueryError::internal(format!("unknown encoding {label}")))?,
        in_place,
        blank: false,
    })
}

/// A multi-byte sequence split at any chunk boundary is still valid, while a truly
/// invalid byte is counted and validation resumes after it.
#[test]
fn validator_handles_split_and_invalid_sequences() {
    let text = "a中文𝄞é".as_bytes();
    for split in 0..=text.len() {
        let mut validator = Utf8Validator::default();
        validator.feed(&text[..split]);
        validator.feed(&text[split..]);
        assert!(validator.valid(true), "split at {split}");
        assert_eq!(validator.sequences, 4);
    }
    let mut validator = Utf8Validator::default();
    validator.feed(&text[..2]);
    // Cut off inside 中: valid while more may follow, invalid once the stream ends.
    assert!(validator.valid(false));
    assert!(!validator.valid(true));

    let mut validator = Utf8Validator::default();
    validator.feed(b"ok \xff then \xe4\xb8");
    validator.feed(b"\xad and \xc3");
    validator.feed(b"(");
    assert_eq!(validator.invalid, 2);
    assert_eq!(validator.sequences, 1);
    assert!(!validator.valid(false));
}

/// Files with nothing but whitespace after an optional byte-order mark are blank,
/// including compressed and UTF-16 ones; one visible character, or a sample that does
/// not reach the end, is not.
#[test]
fn blank_files_are_reported() -> Result<(), QueryError> {
    let whole = Detection::Whole;
    for bytes in [
        &b""[..],
        b"\n\r\n \t\n",
        b"\xef\xbb\xbf",
        b"\xef\xbb\xbf\n",
        b"\xff\xfe\n\x00 \x00",
        b"\xfe\xff",
    ] {
        assert!(detected(bytes, whole)?.blank, "{bytes:?}");
    }
    for bytes in [&b"a"[..], b"\n\n,\n", b"\xff\xfe\n\x00a\x00", b"\x00"] {
        assert!(!detected(bytes, whole)?.blank, "{bytes:?}");
    }
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(b"\n\n")?;
    let (_directory, path) = file("blank.csv.gz", &gz.finish()?)?;
    assert!(detect(&path, whole, &Cancellation::default())?.blank);
    let spaces = vec![b' '; SAMPLE_BYTES + 1];
    assert!(!detected(&spaces, Detection::Sample)?.blank);
    assert!(detected(&spaces, whole)?.blank);
    Ok(())
}

/// UTF-8, ASCII and byte-order marks are recognized; text in legacy encodings is
/// guessed by language.
#[test]
fn detects_common_encodings() -> Result<(), QueryError> {
    let whole = Detection::Whole;
    assert_eq!(detected(CHINESE.as_bytes(), whole)?, expect("utf-8", true)?);
    assert_eq!(detected(b"a,b\n1,2\n", whole)?, expect("utf-8", true)?);
    let bom = [b"\xef\xbb\xbf".as_slice(), CHINESE.as_bytes()].concat();
    assert_eq!(detected(&bom, whole)?, expect("utf-8", true)?);
    let utf16 = [b"\xff\xfe".as_slice(), &encode(CHINESE, "utf-16le")?].concat();
    assert_eq!(detected(&utf16, whole)?, expect("utf-16le", false)?);
    let utf16 = [b"\xfe\xff".as_slice(), &encode(CHINESE, "utf-16be")?].concat();
    assert_eq!(detected(&utf16, whole)?, expect("utf-16be", false)?);

    assert_eq!(
        detected(&encode(CHINESE, "gbk")?, whole)?,
        expect("gbk", false)?
    );
    assert_eq!(
        detected(&encode(JAPANESE, "shift_jis")?, whole)?,
        expect("shift_jis", false)?
    );
    assert_eq!(
        detected(&encode(KOREAN, "euc-kr")?, whole)?,
        expect("euc-kr", false)?
    );
    assert_eq!(
        detected(&encode(WESTERN, "windows-1252")?, whole)?,
        expect("windows-1252", false)?
    );
    Ok(())
}

/// UTF-8 with a few damaged bytes stays UTF-8 (converted with replacements) instead of
/// being misread as a legacy encoding; so does text behind a UTF-8 byte-order mark.
#[test]
fn mostly_valid_utf8_stays_utf8() -> Result<(), QueryError> {
    let damaged = [CHINESE.as_bytes(), b"\xff,\xfe\n"].concat();
    assert_eq!(
        detected(&damaged, Detection::Whole)?,
        expect("utf-8", false)?
    );
    let bom = [b"\xef\xbb\xbf".as_slice(), &encode(CHINESE, "gbk")?].concat();
    assert_eq!(detected(&bom, Detection::Whole)?, expect("utf-8", false)?);
    Ok(())
}

/// A sample sees only its prefix: GBK after it is found only by whole-file detection,
/// and a sequence cut off by the sample limit is not invalid.
#[test]
fn sample_detection_reads_only_the_prefix() -> Result<(), QueryError> {
    let mut bytes = vec![b'a'; SAMPLE_BYTES - 1];
    bytes.extend_from_slice("中\n".as_bytes());
    assert_eq!(detected(&bytes, Detection::Sample)?, expect("utf-8", true)?);
    assert_eq!(detected(&bytes, Detection::Whole)?, expect("utf-8", true)?);

    // GBK after an ASCII sample.
    let mut bytes = vec![b'a'; SAMPLE_BYTES + 1];
    bytes.extend_from_slice(&encode(CHINESE, "gbk")?);
    assert_eq!(detected(&bytes, Detection::Sample)?, expect("utf-8", true)?);
    assert_eq!(detected(&bytes, Detection::Whole)?, expect("gbk", false)?);
    Ok(())
}

/// Conversion reproduces the text exactly, drops a byte-order mark, and replaces
/// malformed bytes with U+FFFD while marking the copy lossy.
#[test]
fn converts_to_utf8_copies() -> Result<(), QueryError> {
    let cancel = Cancellation::default();
    let quota = DiskQuota::default();
    let gbk = TextEncoding::for_label("gbk").ok_or_else(|| QueryError::internal("gbk"))?;
    let (_directory, path) = file("data.csv", &encode(CHINESE, "gbk")?)?;
    let copy = convert(&path, gbk, &quota, &cancel)?;
    assert_eq!(std::fs::read_to_string(copy.path())?, CHINESE);
    assert!(!copy.lossy());
    assert_eq!(
        copy.path()
            .extension()
            .and_then(|extension| extension.to_str()),
        Some("csv")
    );

    let utf16 = [b"\xff\xfe".as_slice(), &encode(CHINESE, "utf-16le")?].concat();
    let (_directory, path) = file("data.csv", &utf16)?;
    let encoding = detect(&path, Detection::Whole, &cancel)?.encoding;
    let copy = convert(&path, encoding, &quota, &cancel)?;
    assert_eq!(std::fs::read_to_string(copy.path())?, CHINESE);

    let damaged = [encode("名字\n", "gbk")?, b"\x81\n".to_vec()].concat();
    let (_directory, path) = file("data.csv", &damaged)?;
    let copy = convert(&path, gbk, &quota, &cancel)?;
    assert_eq!(std::fs::read_to_string(copy.path())?, "名字\n\u{fffd}\n");
    assert!(copy.lossy());
    Ok(())
}

/// Wait up to two seconds for the cleanup thread to remove `folder` and refund every
/// byte charged to `quota`.
fn wait_for_cleanup(folder: &std::path::Path, quota: &DiskQuota) -> Result<(), QueryError> {
    for _ in 0..200 {
        if !folder.exists() && quota.used() == 0 {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Err(QueryError::internal(format!(
        "copy folder exists: {}, charged bytes: {}",
        folder.exists(),
        quota.used()
    )))
}

/// The copy is charged to the disk quota while it exists, and is removed, with its
/// charge refunded, once its last owner is dropped.
#[test]
fn dropping_a_copy_removes_it() -> Result<(), QueryError> {
    let (_directory, path) = file("data.csv", &encode(CHINESE, "gbk")?)?;
    let gbk = TextEncoding::for_label("gbk").ok_or_else(|| QueryError::internal("gbk"))?;
    let quota = DiskQuota::default();
    let copy = convert(&path, gbk, &quota, &Cancellation::default())?;
    let folder = copy
        .path()
        .parent()
        .ok_or_else(|| QueryError::internal("copy has no folder"))?
        .to_owned();
    assert!(folder.exists());
    assert_eq!(quota.used(), std::fs::metadata(copy.path())?.len());
    assert_eq!(quota.used(), CHINESE.len() as u64);
    drop(copy);
    // Removal and the refund run on a cleanup thread.
    wait_for_cleanup(&folder, &quota)
}

/// A copy larger than what remains of the quota fails with `TextCopyDisk` after
/// writing only what fit; the partial copy is removed and its charge refunded, while
/// charges held by other files are left alone.
#[test]
fn copies_beyond_the_quota_fail_and_are_removed() -> Result<(), QueryError> {
    let text = CHINESE.repeat(super::CHUNK_BYTES / CHINESE.len() * 3);
    let (_directory, path) = file("data.csv", &encode(&text, "gbk")?)?;
    let gbk = TextEncoding::for_label("gbk").ok_or_else(|| QueryError::internal("gbk"))?;
    let other = 100;
    let quota = DiskQuota::new(text.len() as u64 / 2 + other)?;
    // Another temporary file already holds part of the budget. The refund below only
    // happens after the partial copy's folder is removed.
    assert!(quota.reserve(other));
    let error = convert(&path, gbk, &quota, &Cancellation::default());
    assert!(
        matches!(error, Err(QueryError::Limit(LimitError::TextCopyDisk))),
        "{error:?}"
    );
    for _ in 0..200 {
        if quota.used() == other {
            quota.release(other);
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Err(QueryError::internal(format!(
        "partial copy still charged: {} bytes",
        quota.used()
    )))
}

/// Gzip files with several members and zstd files with several frames (and a
/// skippable frame) are detected and converted from their decompressed text; damaged
/// compressed data is reported as such.
#[test]
fn compressed_files_are_decompressed() -> Result<(), QueryError> {
    let cancel = Cancellation::default();
    let quota = DiskQuota::default();
    let gbk = encode(CHINESE, "gbk")?;
    let (first, second) = gbk.split_at(gbk.len() / 2);

    let mut gzip = Vec::new();
    for part in [first, second] {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(part)?;
        gzip.extend(encoder.finish()?);
    }
    let mut zstd = Vec::new();
    for part in [first, second] {
        zstd.extend(ruzstd::encoding::compress_to_vec(
            part,
            ruzstd::encoding::CompressionLevel::Fastest,
        ));
        // A skippable frame: magic number, little-endian length, payload.
        zstd.extend_from_slice(&0x184D_2A50_u32.to_le_bytes());
        zstd.extend_from_slice(&3_u32.to_le_bytes());
        zstd.extend_from_slice(b"xyz");
    }
    for (name, bytes) in [("data.csv.gz", gzip), ("data.TSV.zst", zstd)] {
        let (_directory, path) = file(name, &bytes)?;
        let detected = detect(&path, Detection::Whole, &cancel)?;
        assert_eq!(detected, expect("gbk", false)?, "{name}");
        let copy = convert(&path, detected.encoding, &quota, &cancel)?;
        assert_eq!(std::fs::read_to_string(copy.path())?, CHINESE, "{name}");
    }

    for (name, bytes) in [
        ("broken.csv.gz", b"\x1f\x8b\x08\x00garbage".to_vec()),
        ("broken.csv.zst", b"\x28\xb5\x2f\xfdgarbage".to_vec()),
    ] {
        let (_directory, path) = file(name, &bytes)?;
        let error = detect(&path, Detection::Whole, &cancel);
        assert!(
            matches!(
                error,
                Err(QueryError::Unreadable {
                    problem: FileProblem::CorruptCompression,
                    ..
                })
            ),
            "{name}: {error:?}"
        );
    }
    Ok(())
}

/// Missing files are classified, and cancelled work stops with `Cancelled`.
#[test]
fn reports_missing_files_and_cancellation() -> Result<(), QueryError> {
    let directory = tempfile::tempdir()?;
    let missing = detect(
        &directory.path().join("missing.csv"),
        Detection::Whole,
        &Cancellation::default(),
    );
    assert!(matches!(
        missing,
        Err(QueryError::Unreadable {
            problem: FileProblem::NotFound,
            ..
        })
    ));
    let (_directory, path) = file("data.csv", CHINESE.as_bytes())?;
    let cancel = Cancellation::default();
    let quota = DiskQuota::default();
    cancel.cancel();
    assert!(matches!(
        detect(&path, Detection::Whole, &cancel),
        Err(QueryError::Cancelled)
    ));
    assert!(matches!(
        convert(&path, TextEncoding::UTF_8, &quota, &cancel),
        Err(QueryError::Cancelled)
    ));
    Ok(())
}
