//! Context-aware SQL completion for the DuckDB editor.

use gpui_kit::component::input::{CompletionProvider, EditorState, Rope, RopeExt};
use gpui_kit::{App, Task, Window};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    InsertTextFormat, TextEdit,
};
use rowglide_core::Source;
use std::rc::Rc;

/// DuckDB's reserved keywords (`duckdb_keywords()` with category `reserved`), which a
/// column name must quote to be read as an identifier.
const RESERVED: &[&str] = &[
    "all",
    "analyse",
    "analyze",
    "and",
    "any",
    "array",
    "as",
    "asc",
    "asymmetric",
    "both",
    "case",
    "cast",
    "check",
    "collate",
    "column",
    "constraint",
    "create",
    "default",
    "deferrable",
    "desc",
    "describe",
    "distinct",
    "do",
    "else",
    "end",
    "except",
    "false",
    "fetch",
    "for",
    "foreign",
    "from",
    "group",
    "having",
    "in",
    "initially",
    "intersect",
    "into",
    "lambda",
    "lateral",
    "leading",
    "limit",
    "not",
    "null",
    "offset",
    "on",
    "only",
    "or",
    "order",
    "pivot",
    "pivot_longer",
    "pivot_wider",
    "placing",
    "primary",
    "qualify",
    "references",
    "returning",
    "select",
    "show",
    "some",
    "summarize",
    "symmetric",
    "table",
    "then",
    "to",
    "trailing",
    "true",
    "union",
    "unique",
    "unpivot",
    "using",
    "variadic",
    "when",
    "where",
    "window",
    "with",
];

const KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "WITH",
    "AS",
    "DISTINCT",
    "GROUP BY",
    "ORDER BY",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "JOIN",
    "LEFT JOIN",
    "RIGHT JOIN",
    "INNER JOIN",
    "FULL JOIN",
    "CROSS JOIN",
    "UNION",
    "EXCEPT",
    "INTERSECT",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "AND",
    "OR",
    "NOT",
    "NULL",
    "IS NULL",
    "IS NOT NULL",
    "IN",
    "BETWEEN",
    "LIKE",
    "ILIKE",
    "ON",
    "OVER",
    "PARTITION BY",
    "QUALIFY",
    "ASC",
    "DESC",
    "NULLS LAST",
    "NULLS FIRST",
    "USING SAMPLE",
];

const FUNCTIONS: &[&str] = &[
    "COUNT",
    "COUNT DISTINCT",
    "SUM",
    "AVG",
    "MIN",
    "MAX",
    "MEDIAN",
    "COALESCE",
    "CAST",
    "TRY_CAST",
    "LOWER",
    "UPPER",
    "TRIM",
    "LENGTH",
    "REPLACE",
    "REGEXP_MATCHES",
    "STRING_SPLIT",
    "UNNEST",
    "LIST_CONTAINS",
    "ROW_NUMBER",
];

/// Completion items captured from one source schema and static DuckDB vocabulary.
#[derive(Clone)]
pub(crate) struct SqlCompletionProvider {
    /// Static SQL keywords, filtered by the current identifier prefix.
    keywords: Rc<[CompletionItem]>,
    /// DuckDB functions shown alongside keywords and columns.
    functions: Rc<[CompletionItem]>,
    /// Top-level columns from the active Parquet source.
    columns: Rc<[CompletionItem]>,
}

impl SqlCompletionProvider {
    /// Build a provider snapshot without retaining a borrow of the workspace or source tab.
    pub(crate) fn new(source: Option<&Source>) -> Self {
        let keywords = KEYWORDS
            .iter()
            .map(|label| item(label, CompletionItemKind::KEYWORD, None))
            .collect::<Vec<_>>()
            .into();
        let functions = FUNCTIONS
            .iter()
            .map(|label| {
                item(
                    label,
                    CompletionItemKind::FUNCTION,
                    Some("DuckDB function".to_owned()),
                )
            })
            .collect::<Vec<_>>()
            .into();
        let columns = source
            .into_iter()
            .flat_map(|source| source.schema.fields().iter())
            .map(|field| CompletionItem {
                // Match what the user types (the bare name), insert the quoted form.
                filter_text: Some(field.name().clone()),
                ..item(
                    &quote_identifier(field.name()),
                    CompletionItemKind::FIELD,
                    Some(field.data_type().to_string()),
                )
            })
            .collect::<Vec<_>>()
            .into();

        Self {
            keywords,
            functions,
            columns,
        }
    }

    /// Return matching items, preferring columns when the cursor follows `SELECT` or a clause.
    fn matching_items(&self, text: &str, offset: usize) -> (usize, Vec<CompletionItem>) {
        let offset = offset.min(text.len());
        let start = identifier_start(text, offset);
        let query = &text[start..offset];
        let query_lower = query.to_ascii_lowercase();
        let before = text[..start].trim_end().to_ascii_lowercase();
        let column_context = before.ends_with("select")
            || before.ends_with("where")
            || before.ends_with("and")
            || before.ends_with("or")
            || before.ends_with("order by")
            || before.ends_with("group by")
            || before.ends_with("having")
            || before.ends_with("on");

        let mut items = Vec::new();
        if column_context {
            items.extend(filtered(&self.columns, &query_lower));
            items.extend(filtered(&self.functions, &query_lower));
            items.extend(filtered(&self.keywords, &query_lower));
        } else {
            items.extend(filtered(&self.keywords, &query_lower));
            items.extend(filtered(&self.functions, &query_lower));
            items.extend(filtered(&self.columns, &query_lower));
        }
        (start, items)
    }
}

impl CompletionProvider for SqlCompletionProvider {
    /// Produce local completions synchronously through GPUI's ready task.
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        trigger: CompletionContext,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        let source = text.to_string();
        let (start, mut items) = self.matching_items(&source, offset);
        let range = lsp_types::Range {
            start: text.offset_to_position(start),
            end: text.offset_to_position(offset.min(text.len())),
        };
        for completion in &mut items {
            let new_text = completion
                .insert_text
                .clone()
                .unwrap_or_else(|| completion.label.clone());
            completion.text_edit = Some(CompletionTextEdit::Edit(TextEdit { range, new_text }));
        }
        let _ = trigger;
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    /// Trigger after identifier characters or a dot, while manual invocation works anywhere.
    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
        new_text.chars().any(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '.'
        })
    }
}

/// Create one completion item with a stable replacement text.
fn item(label: &str, kind: CompletionItemKind, detail: Option<String>) -> CompletionItem {
    CompletionItem {
        label: label.to_owned(),
        kind: Some(kind),
        detail,
        insert_text: Some(label.to_owned()),
        insert_text_format: Some(InsertTextFormat::PLAIN_TEXT),
        ..Default::default()
    }
}

/// Return the start byte of the identifier immediately before the cursor.
fn identifier_start(text: &str, offset: usize) -> usize {
    text[..offset]
        .char_indices()
        .rev()
        .find(|(_, character)| {
            !(character.is_ascii_alphanumeric() || *character == '_' || *character == '"')
        })
        .map_or(0, |(index, character)| index + character.len_utf8())
}

/// Filter completion items by a case-insensitive prefix of their filter text (the
/// bare column name for columns, otherwise the label). A leading `"` the user typed to
/// start a quoted name is ignored.
fn filtered(items: &[CompletionItem], query: &str) -> Vec<CompletionItem> {
    let query = query.trim_start_matches('"').to_lowercase();
    items
        .iter()
        .filter(|item| {
            item.filter_text
                .as_deref()
                .unwrap_or(&item.label)
                .to_lowercase()
                .starts_with(&query)
        })
        .cloned()
        .collect()
}

/// Quote a column name unless it is a plain SQL identifier that is not reserved.
fn quote_identifier(name: &str) -> String {
    let plain = name.chars().enumerate().all(|(index, character)| {
        character == '_'
            || character.is_ascii_alphanumeric() && index > 0
            || character.is_ascii_alphabetic() && index == 0
    }) && !RESERVED.contains(&name.to_ascii_lowercase().as_str());
    if plain {
        name.to_owned()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

/// Install a provider snapshot for the current SQL editor and active source.
pub(crate) fn install(
    editor: &gpui_kit::Entity<EditorState>,
    source: Option<&Source>,
    cx: &mut App,
) {
    editor.update(cx, |editor, _| {
        editor.lsp_mut().completion_provider = Some(Rc::new(SqlCompletionProvider::new(source)));
    });
}

#[cfg(test)]
mod tests {
    use super::{SqlCompletionProvider, identifier_start, quote_identifier};

    #[test]
    fn filters_keyword_prefixes() {
        let provider = SqlCompletionProvider::new(None);
        let (_, items) = provider.matching_items("SELECT co", 9);
        assert!(items.iter().any(|item| item.label == "COALESCE"));
        assert!(!items.iter().any(|item| item.label == "WHERE"));
    }

    #[test]
    fn finds_identifier_start_without_slicing_utf8() {
        assert_eq!(identifier_start("SELECT 城", "SELECT 城".len()), 10);
    }

    #[test]
    fn quotes_non_plain_column_names() {
        assert_eq!(quote_identifier("city"), "city");
        assert_eq!(quote_identifier("publish date"), "\"publish date\"");
        assert_eq!(quote_identifier("Order"), "\"Order\"");
        assert_eq!(quote_identifier("group"), "\"group\"");
        assert_eq!(quote_identifier("orders"), "orders");
    }

    /// Quoted column names match the bare text the user types, with or without the
    /// opening quote.
    #[test]
    fn quoted_columns_match_their_names() -> Result<(), &'static str> {
        use arrow_schema::{DataType, Field, Schema};
        use rowglide_core::Backend;
        use std::sync::Arc;
        let mut source = rowglide_core::MockBackend
            .sources()
            .into_iter()
            .next()
            .ok_or("Mock backend has no source")?;
        source.schema = Arc::new(Schema::new(vec![
            Field::new("publish date", DataType::Utf8, true),
            Field::new("order", DataType::Int64, true),
            Field::new("城市", DataType::Utf8, true),
        ]));
        let provider = SqlCompletionProvider::new(Some(&source));
        for (text, label) in [
            ("SELECT pu", "\"publish date\""),
            ("SELECT \"pu", "\"publish date\""),
            ("SELECT ord", "\"order\""),
        ] {
            let (_, items) = provider.matching_items(text, text.len());
            assert_eq!(
                items.first().map(|item| item.label.as_str()),
                Some(label),
                "{text}"
            );
        }
        Ok(())
    }
}
