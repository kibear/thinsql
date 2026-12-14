//! SQL 编辑器辅助：创建编辑器、取选区或全文、元数据补全。

use std::rc::Rc;

use gpui_kit::component::input::{
    CompletionProvider, EditorState, Rope,
};
use gpui_kit::*;
use lsp_types::{
    CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit, Position, Range,
    TextEdit,
};

use crate::state::{AppState, TabId};

pub fn create_editor<T>(
    sql: &str,
    app_state: &Entity<AppState>,
    tab_id: TabId,
    window: &mut Window,
    cx: &mut Context<T>,
) -> Entity<EditorState> {
    let provider = Rc::new(SqlCompletionProvider {
        app_state: app_state.clone(),
        tab_id,
    });
    cx.new(|cx| {
        let mut editor = EditorState::new(window, cx)
            .language("sql")
            .default_value(sql)
            .searchable(true);
        editor.lsp_mut().completion_provider = Some(provider);
        editor
    })
}

/// 只读 SQL 查看器：DDL 等展示场景，带语法高亮、可复制，无补全。
pub fn create_sql_viewer<T>(
    sql: &str,
    window: &mut Window,
    cx: &mut Context<T>,
) -> Entity<EditorState> {
    cx.new(|cx| {
        EditorState::new(window, cx)
            .language("sql")
            .default_value(sql)
    })
}

/// 执行用的 SQL：选区优先，没有选区就是全文。
pub fn sql_to_run(editor: &Entity<EditorState>, app: &App) -> String {
    let state = editor.read(app);
    let selected = state.selected_text().to_string();
    if selected.trim().is_empty() {
        state.value().to_string()
    } else {
        selected
    }
}

/// 「执行所有」始终针对整段文本，不看选区。
pub fn full_sql(editor: &Entity<EditorState>, app: &App) -> String {
    editor.read(app).value().to_string()
}

pub fn set_editor_sql(editor: &Entity<EditorState>, sql: &str, window: &mut Window, cx: &mut App) {
    editor.update(cx, |state, cx| {
        state.set_value(sql, window, cx);
    });
}

struct SqlCompletionProvider {
    app_state: Entity<AppState>,
    tab_id: TabId,
}

impl CompletionProvider for SqlCompletionProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _trigger: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        let text = text.to_string();
        let prefix = word_prefix(&text, offset);
        let prefix_lower = prefix.to_ascii_lowercase();
        let start = offset.saturating_sub(prefix.len());
        let (line, character) = offset_to_position(&text, start);
        let end_pos = offset_to_position(&text, offset);

        let mut labels: Vec<String> = SQL_KEYWORDS
            .iter()
            .copied()
            .filter(|k| k.to_ascii_lowercase().starts_with(&prefix_lower))
            .map(|k| k.to_string())
            .collect();

        let state = self.app_state.read(cx);
        if let Some(tab) = state.tab(self.tab_id) {
            if let Some(conn_id) = tab.conn_id.as_deref() {
                if let Some(entry) = state.entry(conn_id) {
                    let schema = tab
                        .schema
                        .as_deref()
                        .or(entry.cfg.database.as_deref());
                    for (sch, kinds) in &entry.objects {
                        if schema.is_some_and(|s| s != sch.as_str()) {
                            continue;
                        }
                        for names in kinds.values() {
                            for name in names {
                                if name.to_ascii_lowercase().starts_with(&prefix_lower) {
                                    labels.push(name.clone());
                                }
                            }
                        }
                    }
                    // 当前结果列名（表预览后可用）
                    if let Some(result) = &tab.result {
                        for col in &result.columns {
                            if col.name.to_ascii_lowercase().starts_with(&prefix_lower) {
                                labels.push(col.name.clone());
                            }
                        }
                    }
                }
            }
        }

        labels.sort();
        labels.dedup();
        labels.truncate(80);

        let items: Vec<CompletionItem> = labels
            .into_iter()
            .map(|label| CompletionItem {
                label: label.clone(),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range: Range::new(
                        Position::new(line, character),
                        Position::new(end_pos.0, end_pos.1),
                    ),
                    new_text: label,
                })),
                ..Default::default()
            })
            .collect();

        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        !new_text.is_empty()
            && new_text
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '.')
    }
}

fn word_prefix(text: &str, offset: usize) -> String {
    let before = &text[..offset.min(text.len())];
    let mut end = before.len();
    while end > 0 {
        let ch = before[..end].chars().next_back().unwrap();
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' {
            end -= ch.len_utf8();
        } else {
            break;
        }
    }
    before[end..].to_string()
}

fn offset_to_position(text: &str, offset: usize) -> (u32, u32) {
    let offset = offset.min(text.len());
    let mut line = 0u32;
    let mut last = 0usize;
    for (idx, _) in text[..offset].match_indices('\n') {
        line += 1;
        last = idx + 1;
    }
    let character = text[last..offset].chars().count() as u32;
    (line, character)
}

const SQL_KEYWORDS: &[&str] = &[
    "SELECT", "FROM", "WHERE", "JOIN", "INNER", "LEFT", "RIGHT", "FULL", "OUTER",
    "ON", "AND", "OR", "NOT", "IN", "EXISTS", "BETWEEN", "LIKE", "ILIKE", "IS",
    "NULL", "AS", "ORDER", "BY", "GROUP", "HAVING", "LIMIT", "OFFSET", "INSERT",
    "INTO", "VALUES", "UPDATE", "SET", "DELETE", "CREATE", "ALTER", "DROP",
    "TABLE", "INDEX", "VIEW", "WITH", "UNION", "ALL", "DISTINCT", "CASE", "WHEN",
    "THEN", "ELSE", "END", "TRUE", "FALSE", "RETURNING", "EXPLAIN", "ANALYZE",
    "BEGIN", "COMMIT", "ROLLBACK", "TRUNCATE", "CASCADE", "PRIMARY", "KEY",
    "FOREIGN", "REFERENCES", "DEFAULT", "COUNT", "SUM", "AVG", "MIN", "MAX",
];
