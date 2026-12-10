//! UI-only localization, system-language selection and presentation boundaries.
//!
//! Catalogs are embedded by rust-i18n at compile time. Initialize once before GPUI
//! constructs controls; no translation files or locale environment changes are needed.

use gpui_kit::App;
use gpui_kit::SharedString;
use rowglide_core::QueryError;
use std::borrow::Cow;

/// User-selectable interface language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Language {
    /// English interface.
    #[default]
    English,
    /// Simplified Chinese interface.
    Chinese,
}

/// Application-global language preference used by the menu and localization layer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LanguageSettings {
    /// Language currently selected by the user.
    pub(crate) language: Language,
}

impl gpui_kit::Global for LanguageSettings {}

/// Translate an embedded message for GPUI, retaining static catalog text without copying.
macro_rules! tr {
    ($($args:tt)*) => { $crate::i18n::shared(rust_i18n::t!($($args)*)) };
}
pub(crate) use tr;

/// Translate directly into owned text for errors, retained state and non-GPUI helpers.
macro_rules! tr_string {
    ($($args:tt)*) => { rust_i18n::t!($($args)*).into_owned() };
}
pub(crate) use tr_string;

/// Keep borrowed catalog text static and convert interpolated owned text for GPUI.
/// `SharedString::from(Cow)` copies in this GPUI version; `new_static` explicitly
/// preserves the borrowed pointer. Owned text uses GPUI's normal storage conversion.
pub(crate) fn shared(text: Cow<'static, str>) -> SharedString {
    match text {
        Cow::Borrowed(text) => SharedString::new_static(text),
        Cow::Owned(text) => SharedString::from(text),
    }
}

/// Select Chinese only when the system's first preferred language is Chinese.
/// Region/script variants and Unix encoding suffixes are accepted; missing or other
/// languages use English. Lower-priority system preferences are deliberately ignored.
fn supported_locale(preferred: Option<&str>) -> &'static str {
    let language = preferred
        .unwrap_or("")
        .trim()
        .split(['-', '_', '.', '@'])
        .next()
        .unwrap_or("");
    if language.eq_ignore_ascii_case("zh") {
        "zh-CN"
    } else {
        "en"
    }
}

/// Choose the desktop language before constructing controls and synchronize GPUI Kit.
/// sys-locale reads the native first preference on macOS/Windows and locale settings
/// on Unix. Chinese variants share the initial Simplified Chinese catalog.
pub(crate) fn initialize(cx: &mut App) {
    let language = crate::preferences::get(cx)
        .read(rowglide_core::Setting::Language)
        .map(|value| match value.as_str() {
            "zh-CN" => Language::Chinese,
            _ => Language::English,
        })
        .unwrap_or_else(|| {
            if supported_locale(sys_locale::get_locale().as_deref()) == "zh-CN" {
                Language::Chinese
            } else {
                Language::English
            }
        });
    cx.set_global(LanguageSettings { language });
    apply(language);
}

/// Return the selected interface language, defaulting to English for headless callers.
pub(crate) fn language(cx: &App) -> Language {
    cx.try_global::<LanguageSettings>()
        .map(|settings| settings.language)
        .unwrap_or_default()
}

/// Persist and immediately apply a user-selected interface language.
pub(crate) fn set_language(language: Language, cx: &mut App) {
    cx.set_global(LanguageSettings { language });
    apply(language);
    if let Err(error) =
        crate::preferences::get(cx).write(rowglide_core::Setting::Language, language.locale())
    {
        eprintln!("failed to persist language preference: {error}");
    }
}

impl Language {
    /// Return the stable locale identifier used by both translation catalogs.
    pub(crate) const fn locale(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Chinese => "zh-CN",
        }
    }
}

/// Switch the process-wide translation locale of Rowglide's catalogs and GPUI Kit's
/// built-in component strings to `language`.
///
/// Affects text produced from now on; it neither persists the choice nor redraws
/// existing views, which callers handle.
fn apply(language: Language) {
    let locale = language.locale();
    rust_i18n::set_locale(locale);
    gpui_kit::component::set_locale(locale);
}

/// Localize every typed query failure while preserving engine and file-format details.
/// Core errors are locale-independent and structured; only engine messages and internal
/// invariant descriptions are embedded verbatim.
pub(crate) fn query_error(error: &QueryError) -> String {
    match error {
        QueryError::Filter(error) => filter_error(error),
        QueryError::SourceChanged => tr_string!("files.changed"),
        QueryError::Cancelled => tr_string!("errors.cancelled"),
        QueryError::Request(error) => request_error(error),
        QueryError::Limit(error) => limit_error(error),
        QueryError::Data(source) => tr_string!("errors.arrow", error = source),
        QueryError::Unreadable { problem, .. } => file_problem(*problem),
        QueryError::Dataset(error) => dataset_error(error),
        QueryError::Io(source) => tr_string!("errors.io", error = source),
        QueryError::Format(source) => tr_string!("errors.format", error = source),
        QueryError::Engine(source) => tr_string!("errors.engine", error = source),
        QueryError::Sql(source) => tr_string!("errors.sql", error = source),
        QueryError::CacheIo(source) => tr_string!("errors.cache", error = source),
        QueryError::TextCopy(source) => tr_string!("errors.text_copy", error = source),
        QueryError::Export(source) => tr_string!("errors.export", error = source),
        QueryError::CacheRead(source) => {
            tr_string!("errors.cache_read", error = query_error(source))
        }
        QueryError::Internal(message) => tr_string!("errors.internal", error = message),
    }
}

/// Explain a recognized unreadable-file cause in one short sentence.
fn file_problem(problem: rowglide_core::FileProblem) -> String {
    use rowglide_core::FileProblem;
    match problem {
        FileProblem::NotFound => tr_string!("errors.file.not_found"),
        FileProblem::PermissionDenied => tr_string!("errors.file.permission_denied"),
        FileProblem::NotParquet => tr_string!("errors.file.not_parquet"),
        FileProblem::Encrypted => tr_string!("errors.file.encrypted"),
        FileProblem::CorruptParquet => tr_string!("errors.file.corrupt_parquet"),
        FileProblem::CorruptData => tr_string!("errors.file.corrupt_data"),
        FileProblem::NotUtf8 => tr_string!("errors.file.not_utf8"),
        FileProblem::CorruptCompression => tr_string!("errors.file.corrupt_compression"),
        FileProblem::CsvLayout => tr_string!("errors.file.csv_layout"),
        FileProblem::EmptyText => tr_string!("errors.file.empty_text"),
        FileProblem::CsvColumns { line } => tr_string!("errors.file.csv_columns", line = line),
        FileProblem::CsvMissingColumns { line } => {
            tr_string!("errors.file.csv_missing_columns", line = line)
        }
        FileProblem::CsvValue { line } => tr_string!("errors.file.csv_value", line = line),
        FileProblem::CsvLongLine { line } => {
            tr_string!("errors.file.csv_long_line", line = line)
        }
        FileProblem::CsvRow { line } => tr_string!("errors.file.csv_row", line = line),
        FileProblem::JsonSyntax { line } => tr_string!("errors.file.json_syntax", line = line),
        FileProblem::JsonValue { line } => tr_string!("errors.file.json_value", line = line),
        FileProblem::JsonLongLine => tr_string!("errors.file.json_long_line"),
    }
}

/// Describe what a rejected filter literal should look like in the interface language.
fn value_problem(problem: rowglide_core::ValueProblem) -> String {
    use rowglide_core::ValueProblem;
    match problem {
        ValueProblem::SignedInteger => tr_string!("filters.expect.signed_integer"),
        ValueProblem::UnsignedInteger => tr_string!("filters.expect.unsigned_integer"),
        ValueProblem::FiniteNumber => tr_string!("filters.expect.finite_number"),
        ValueProblem::Boolean => tr_string!("filters.expect.boolean"),
        ValueProblem::Decimal => tr_string!("filters.expect.decimal"),
        ValueProblem::DateSyntax => tr_string!("filters.expect.date_syntax"),
        ValueProblem::CalendarDate => tr_string!("filters.expect.calendar_date"),
        ValueProblem::TimestampSyntax { zoned: false } => {
            tr_string!("filters.expect.timestamp_syntax")
        }
        ValueProblem::TimestampSyntax { zoned: true } => {
            tr_string!("filters.expect.timestamp_syntax_zoned")
        }
        ValueProblem::TimeSyntax => tr_string!("filters.expect.time_syntax"),
        ValueProblem::TimeOfDay => tr_string!("filters.expect.time_of_day"),
        ValueProblem::Offset => tr_string!("filters.expect.offset"),
        ValueProblem::UnexpectedOffset => tr_string!("filters.expect.unexpected_offset"),
        ValueProblem::MissingOffset => tr_string!("filters.expect.missing_offset"),
        ValueProblem::Fraction => tr_string!("filters.expect.fraction"),
        ValueProblem::ZonedFraction => tr_string!("filters.expect.zoned_fraction"),
        ValueProblem::TimestampRange => tr_string!("filters.expect.timestamp_range"),
    }
}

/// Explain why a folder cannot be opened as one Parquet dataset.
///
/// Relative part and folder paths are shown verbatim; a part failure keeps the
/// translated cause of the underlying error.
fn dataset_error(error: &rowglide_core::DatasetError) -> String {
    use rowglide_core::DatasetError;
    match error {
        DatasetError::NoParquetFiles => tr_string!("errors.dataset.no_parquet"),
        DatasetError::DeltaTable => tr_string!("errors.dataset.delta"),
        DatasetError::IcebergTable => tr_string!("errors.dataset.iceberg"),
        DatasetError::UnsupportedDirectory(path) => {
            tr_string!("errors.dataset.directory", path = path.display())
        }
        DatasetError::InconsistentPartitions(path) => {
            tr_string!("errors.dataset.partitions", path = path.display())
        }
        DatasetError::SchemaMismatch { part, reference } => tr_string!(
            "errors.dataset.schema",
            part = part.display(),
            reference = reference.display()
        ),
        DatasetError::Part { part, source } => tr_string!(
            "errors.dataset.part",
            part = part.display(),
            error = query_error(source)
        ),
    }
}

/// Maximum characters kept by [`brief`] for transient notifications.
const BRIEF_CHARS: usize = 200;

/// Shorten a possibly multi-line diagnostic for a notification or status line.
///
/// Keeps only the first non-blank line, so engine context such as the failing SQL and
/// sniffer settings is dropped, and limits it to [`BRIEF_CHARS`] characters with an
/// ellipsis. Full diagnostics remain available from the error's `source` chain.
pub(crate) fn brief(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if line.chars().count() <= BRIEF_CHARS {
        return line.to_owned();
    }
    let mut short: String = line.chars().take(BRIEF_CHARS - 1).collect();
    short.push('…');
    short
}

/// Translate a correctable request failure; column names are kept verbatim.
fn request_error(error: &rowglide_core::RequestError) -> String {
    use rowglide_core::{Operation, RequestError};
    match error {
        RequestError::Unsupported(Operation::OpenFile) => {
            tr_string!("errors.request.open_unsupported")
        }
        RequestError::Unsupported(Operation::ReloadFile) => {
            tr_string!("errors.request.reload_unsupported")
        }
        RequestError::Unsupported(Operation::SelectColumns) => {
            tr_string!("errors.request.columns_unsupported")
        }
        RequestError::Unsupported(Operation::Metadata) => {
            tr_string!("errors.request.metadata_unsupported")
        }
        RequestError::Unsupported(Operation::TextFallback) => {
            tr_string!("errors.request.text_fallback_unsupported")
        }
        RequestError::Unsupported(Operation::DetectEncoding) => {
            tr_string!("errors.request.detect_encoding_unsupported")
        }
        RequestError::Unsupported(Operation::PadRows) => {
            tr_string!("errors.request.pad_rows_unsupported")
        }
        RequestError::Unsupported(Operation::WidenRows) => {
            tr_string!("errors.request.widen_rows_unsupported")
        }
        RequestError::Unsupported(Operation::ReadLongLines) => {
            tr_string!("errors.request.read_long_lines_unsupported")
        }
        RequestError::Unsupported(Operation::Export) => {
            tr_string!("errors.request.export_unsupported")
        }
        RequestError::Unsupported(Operation::ColumnStats) => {
            tr_string!("errors.request.stats_unsupported")
        }
        RequestError::ExportOverwritesSource => tr_string!("errors.request.export_source"),
        RequestError::ExportIntoDataset => tr_string!("errors.request.export_dataset"),
        RequestError::NotAFile => tr_string!("errors.request.not_a_file"),
        RequestError::UnsupportedFormat => tr_string!("errors.request.format"),
        RequestError::NonUtf8Path => tr_string!("errors.request.non_utf8_path"),
        RequestError::SourceUnavailable => tr_string!("errors.request.source_unavailable"),
        RequestError::NoColumnsSelected => tr_string!("errors.request.no_columns"),
        RequestError::InvalidColumn(column) => {
            tr_string!("errors.request.invalid_column", column = column)
        }
        RequestError::NotSingleQuery => tr_string!("errors.request.single_query"),
        RequestError::SortColumnMissing => tr_string!("errors.request.sort_column"),
        RequestError::InvalidRange => tr_string!("browse.invalid"),
        RequestError::EmptyCacheDirectory => tr_string!("errors.request.empty_cache_dir"),
        RequestError::CacheDirectoryUnavailable => tr_string!("errors.request.no_cache_dir"),
        RequestError::NonPositiveBudget => tr_string!("errors.request.budget"),
        RequestError::RowUnavailable => tr_string!("errors.request.row_unavailable"),
    }
}

/// Translate a resource-budget failure, formatting byte limits in whole MiB.
fn limit_error(error: &rowglide_core::LimitError) -> String {
    use rowglide_core::LimitError;
    let mib = |bytes: usize| bytes / (1024 * 1024);
    match error {
        LimitError::Metadata { bytes } => tr_string!("errors.limit.metadata", mib = mib(*bytes)),
        LimitError::MemoryCache => tr_string!("errors.limit.memory_cache"),
        LimitError::MemoryReclaim => tr_string!("errors.limit.memory_reclaim"),
        LimitError::BatchIndex { batches } => {
            tr_string!("errors.limit.batch_index", batches = batches)
        }
        LimitError::DiskCache => tr_string!("errors.limit.disk_cache"),
        LimitError::TextCopyDisk => tr_string!("errors.limit.text_copy_disk"),
        LimitError::CsvFields { fields } => tr_string!("errors.limit.csv_fields", fields = fields),
        LimitError::PendingReads => tr_string!("errors.limit.pending_reads"),
        LimitError::DatasetParts { parts } => {
            tr_string!("errors.limit.dataset_parts", parts = parts)
        }
    }
}

/// Translate structural predicate errors; preserve exact parser expectations as diagnostics.
fn filter_error(error: &rowglide_core::FilterError) -> String {
    use rowglide_core::FilterError;
    match error {
        FilterError::SchemaChanged => tr_string!("filters.schema"),
        FilterError::Column(column) => tr_string!("filters.bad_column", column = column + 1),
        FilterError::UnsupportedType => tr_string!("filters.unsupported"),
        FilterError::Operator => tr_string!("filters.bad_operator"),
        FilterError::Value(problem) => {
            tr_string!("filters.bad_value", detail = value_problem(*problem))
        }
        FilterError::ValueType => tr_string!("filters.value_type"),
        FilterError::NoTextColumns => tr_string!("filters.no_text"),
        FilterError::Condition { index, source } => tr_string!(
            "filters.condition",
            index = index,
            error = filter_error(source)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::supported_locale;
    use serde_json::Value;
    use std::borrow::Cow;
    use std::collections::{BTreeMap, BTreeSet};

    /// Borrowed messages, including long catalog entries, retain their original storage.
    #[test]
    fn shared_catalog_text_preserves_borrowed_storage() -> Result<(), &'static str> {
        for locale in ["en", "zh-CN"] {
            let text = rust_i18n::t!("info.schema_hint", locale = locale);
            let Cow::Borrowed(original) = text else {
                return Err("Static catalog lookup unexpectedly allocated");
            };
            let translated = tr!("info.schema_hint", locale = locale);
            assert_eq!(translated.as_str(), original);
            assert_eq!(translated.as_ptr(), original.as_ptr());
            assert_eq!(translated.clone().as_ptr(), original.as_ptr());
        }
        Ok(())
    }

    /// Interpolated translations own their output after temporary inputs are released.
    /// The owned-string boundary preserves the same translated text without GPUI conversion.
    #[test]
    fn interpolated_text_survives_temporary_inputs() {
        let translated = {
            let name = String::from("temporary-name-long-enough-to-exceed-inline-storage.parquet");
            tr!("files.close", locale = "zh-CN", name = name)
        };
        assert_eq!(
            translated.as_str(),
            "关闭 temporary-name-long-enough-to-exceed-inline-storage.parquet"
        );
        assert_eq!(
            tr_string!("files.close", locale = "zh-CN", name = "中文.parquet"),
            "关闭 中文.parquet"
        );
        assert_eq!(tr!("common.ready", locale = "fr").as_str(), "Ready");
    }

    /// Flatten catalog leaves so translated keys can be compared without relying on order.
    fn messages(value: &Value, prefix: &str, leaves: &mut BTreeMap<String, String>) {
        match value {
            Value::Object(entries) => {
                for (key, value) in entries {
                    let path = if prefix.is_empty() {
                        key.clone()
                    } else {
                        format!("{prefix}.{key}")
                    };
                    messages(value, &path, leaves);
                }
            }
            Value::String(message) => {
                leaves.insert(prefix.to_string(), message.clone());
            }
            _ => {}
        }
    }

    /// Extract named interpolation parameters without interpreting user-provided data.
    fn parameters(message: &str) -> BTreeSet<&str> {
        message
            .split("%{")
            .skip(1)
            .filter_map(|part| part.split_once('}').map(|(name, _)| name))
            .collect()
    }

    /// Every embedded key has matching English/Chinese text and interpolation parameters.
    /// Explicit locale lookups also verify that rust-i18n actually loads both catalogs.
    #[test]
    fn catalogs_have_matching_keys_and_parameters() -> Result<(), serde_json::Error> {
        let mut english = BTreeMap::new();
        let mut chinese = BTreeMap::new();
        messages(
            &serde_json::from_str(include_str!("../locales/en.json"))?,
            "",
            &mut english,
        );
        messages(
            &serde_json::from_str(include_str!("../locales/zh-CN.json"))?,
            "",
            &mut chinese,
        );
        assert_eq!(
            english.keys().collect::<Vec<_>>(),
            chinese.keys().collect::<Vec<_>>()
        );
        for (key, text) in &english {
            let translated = &chinese[key];
            assert!(!text.trim().is_empty(), "Empty English message: {key}");
            assert!(
                !translated.trim().is_empty(),
                "Empty Chinese message: {key}"
            );
            assert_eq!(
                parameters(text),
                parameters(translated),
                "Parameters differ: {key}"
            );
            assert_eq!(rust_i18n::t!(key.as_str(), locale = "en"), text.as_str());
            assert_eq!(
                rust_i18n::t!(key.as_str(), locale = "zh-CN"),
                translated.as_str()
            );
        }
        Ok(())
    }

    /// Every literal key passed to `tr!` or `tr_string!` in the crate's sources exists
    /// in the English catalog (which the test above matches against Chinese), so no
    /// control shows a raw key.
    #[test]
    fn keys_used_in_code_exist() -> Result<(), Box<dyn std::error::Error>> {
        let mut english = BTreeMap::new();
        messages(
            &serde_json::from_str(include_str!("../locales/en.json"))?,
            "",
            &mut english,
        );
        let mut folders = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
        let mut missing = Vec::new();
        let mut checked = 0;
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder)? {
                let path = entry?.path();
                if path.is_dir() {
                    folders.push(path);
                    continue;
                }
                if path.extension().is_none_or(|extension| extension != "rs") {
                    continue;
                }
                let source = std::fs::read_to_string(&path)?;
                for call in ["tr!(\"", "tr_string!(\""] {
                    for (start, _) in source.match_indices(call) {
                        // Skip longer macro names ending the same way, such as `include_str!`.
                        let preceding = source[..start].chars().next_back();
                        if preceding.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                            continue;
                        }
                        let rest = &source[start + call.len()..];
                        let Some(key) = rest.split('"').next() else {
                            continue;
                        };
                        // Skip the macro definitions' own patterns.
                        if key.is_empty() || key.contains(['$', ' ', '{']) {
                            continue;
                        }
                        checked += 1;
                        if !english.contains_key(key) {
                            missing.push(format!("{}: {key}", path.display()));
                        }
                    }
                }
            }
        }
        assert!(
            checked > 100,
            "Only {checked} keys found; is the scan broken?"
        );
        assert!(missing.is_empty(), "Missing keys: {missing:#?}");
        Ok(())
    }

    /// Use only the first native preference and normalize Chinese region/script variants.
    #[test]
    fn system_language_selection() {
        for locale in [
            "zh",
            "zh-CN",
            "zh_TW",
            "zh-Hans",
            "zh-Hant-HK",
            "ZH_cn.UTF-8",
            " zh_CN@variant ",
        ] {
            assert_eq!(supported_locale(Some(locale)), "zh-CN");
        }
        for locale in [
            None,
            Some(""),
            Some("en-US"),
            Some("ja"),
            Some("zhish"),
            Some("C"),
            Some("POSIX"),
        ] {
            assert_eq!(supported_locale(locale), "en");
        }
    }

    /// Translate explicit locales without mutating process-global language state.
    /// Interpolated user data stays verbatim and an unsupported locale falls back to English.
    #[test]
    fn explicit_catalogs_and_fallback_preserve_values() {
        assert_eq!(rust_i18n::t!("common.ready", locale = "en"), "Ready");
        assert_eq!(rust_i18n::t!("common.ready", locale = "zh-CN"), "就绪");
        assert_eq!(rust_i18n::t!("common.ready", locale = "fr"), "Ready");
        assert_eq!(
            rust_i18n::t!("files.close", locale = "zh-CN", name = "中文.parquet"),
            "关闭 中文.parquet"
        );
        assert_eq!(
            rust_i18n::t!(
                "sql.failed",
                locale = "zh-CN",
                rows = 12,
                elapsed = "381 ms",
                error = "raw diagnostic"
            ),
            "已加载 12 行 · 部分结果 · 381 ms · raw diagnostic"
        );
    }

    /// Notifications keep only the first non-blank line and cap its length.
    #[test]
    fn brief_keeps_first_line_and_limits_length() {
        assert_eq!(
            super::brief("\n  IO Error: denied  \n\nLINE 1: SELECT 1"),
            "IO Error: denied"
        );
        let short = super::brief(&"界".repeat(500));
        assert_eq!(short.chars().count(), super::BRIEF_CHARS);
        assert!(short.ends_with('…'));
        assert_eq!(super::brief(""), "");
    }

    /// Every filter literal expectation resolves to catalog text inside the value message.
    #[test]
    fn value_problems_have_translations() {
        use rowglide_core::{FilterError, QueryError, ValueProblem};
        for problem in [
            ValueProblem::SignedInteger,
            ValueProblem::UnsignedInteger,
            ValueProblem::FiniteNumber,
            ValueProblem::Boolean,
            ValueProblem::Decimal,
            ValueProblem::DateSyntax,
            ValueProblem::CalendarDate,
            ValueProblem::TimestampSyntax { zoned: false },
            ValueProblem::TimestampSyntax { zoned: true },
            ValueProblem::TimeSyntax,
            ValueProblem::TimeOfDay,
            ValueProblem::Offset,
            ValueProblem::UnexpectedOffset,
            ValueProblem::MissingOffset,
            ValueProblem::Fraction,
            ValueProblem::ZonedFraction,
            ValueProblem::TimestampRange,
        ] {
            let detail = super::value_problem(problem);
            assert!(!detail.starts_with("filters."), "{detail}");
            let text = super::query_error(&QueryError::from(FilterError::Value(problem)));
            assert!(text.contains(&detail) && !text.contains("%{"), "{text}");
        }
    }

    /// Every structured request, budget and file failure resolves to catalog text, not a raw key.
    #[test]
    fn structured_errors_have_translations() {
        use rowglide_core::{
            DatasetError, FileProblem, LimitError, Operation, QueryError, RequestError,
        };
        let request = [
            RequestError::Unsupported(Operation::OpenFile),
            RequestError::Unsupported(Operation::ReloadFile),
            RequestError::Unsupported(Operation::SelectColumns),
            RequestError::Unsupported(Operation::Metadata),
            RequestError::Unsupported(Operation::TextFallback),
            RequestError::Unsupported(Operation::DetectEncoding),
            RequestError::Unsupported(Operation::PadRows),
            RequestError::Unsupported(Operation::WidenRows),
            RequestError::Unsupported(Operation::ReadLongLines),
            RequestError::NotAFile,
            RequestError::UnsupportedFormat,
            RequestError::NonUtf8Path,
            RequestError::SourceUnavailable,
            RequestError::NoColumnsSelected,
            RequestError::InvalidColumn("price".into()),
            RequestError::NotSingleQuery,
            RequestError::SortColumnMissing,
            RequestError::InvalidRange,
            RequestError::EmptyCacheDirectory,
            RequestError::CacheDirectoryUnavailable,
            RequestError::NonPositiveBudget,
            RequestError::RowUnavailable,
        ]
        .map(QueryError::from);
        let limit = [
            LimitError::Metadata { bytes: 8 << 20 },
            LimitError::MemoryCache,
            LimitError::MemoryReclaim,
            LimitError::BatchIndex { batches: 65536 },
            LimitError::DiskCache,
            LimitError::TextCopyDisk,
            LimitError::CsvFields { fields: 16_384 },
            LimitError::PendingReads,
        ]
        .map(QueryError::from);
        for error in request.iter().chain(&limit) {
            let text = super::query_error(error);
            assert!(
                !text.starts_with("errors.") && !text.starts_with("browse."),
                "{text}"
            );
        }
        for problem in [
            FileProblem::NotFound,
            FileProblem::PermissionDenied,
            FileProblem::NotParquet,
            FileProblem::Encrypted,
            FileProblem::CorruptParquet,
            FileProblem::CorruptData,
            FileProblem::NotUtf8,
            FileProblem::CorruptCompression,
            FileProblem::CsvLayout,
            FileProblem::EmptyText,
            FileProblem::CsvColumns { line: 30_002 },
            FileProblem::CsvMissingColumns { line: 30_002 },
            FileProblem::CsvValue { line: 30_002 },
            FileProblem::CsvLongLine { line: 30_002 },
            FileProblem::CsvRow { line: 30_002 },
            FileProblem::JsonSyntax { line: 30_002 },
            FileProblem::JsonValue { line: 30_002 },
            FileProblem::JsonLongLine,
        ] {
            let text = super::query_error(&QueryError::Unreadable {
                problem,
                source: "raw diagnostic".into(),
            });
            assert!(
                !text.starts_with("errors.") && !text.contains("raw"),
                "{text}"
            );
            // Row-level CSV and JSON Lines problems name the reported line.
            if matches!(
                problem,
                FileProblem::CsvColumns { .. }
                    | FileProblem::CsvMissingColumns { .. }
                    | FileProblem::CsvValue { .. }
                    | FileProblem::CsvRow { .. }
                    | FileProblem::JsonSyntax { .. }
                    | FileProblem::JsonValue { .. }
            ) {
                assert!(text.contains("30002"), "{text}");
            }
        }
        for error in [
            DatasetError::NoParquetFiles,
            DatasetError::DeltaTable,
            DatasetError::IcebergTable,
            DatasetError::UnsupportedDirectory("sales".into()),
            DatasetError::InconsistentPartitions("year=2024/part-0.parquet".into()),
            DatasetError::SchemaMismatch {
                part: "part-1.parquet".into(),
                reference: "part-0.parquet".into(),
            },
            DatasetError::Part {
                part: "part-2.parquet".into(),
                source: Box::new(QueryError::Unreadable {
                    problem: FileProblem::NotParquet,
                    source: "raw diagnostic".into(),
                }),
            },
        ] {
            let text = super::query_error(&error.into());
            assert!(
                !text.starts_with("errors.") && !text.contains("raw"),
                "{text}"
            );
        }
        let limit = super::query_error(&LimitError::DatasetParts { parts: 10_000 }.into());
        assert!(limit.contains("10000"), "{limit}");
        let column = super::query_error(&RequestError::InvalidColumn("price".into()).into());
        assert!(column.contains("price"));
        let metadata = super::query_error(&LimitError::Metadata { bytes: 8 << 20 }.into());
        assert!(metadata.contains('8'), "{metadata}");
    }
}
