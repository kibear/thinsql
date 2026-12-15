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
use thinsql_core::{common_sql_functions, common_sql_functions_generic};
use thinsql_core::model::TableRef;

use crate::sql_context::{alias_to_table_map, split_qualifier_prefix};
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
        let (qualifier, name_prefix) = split_qualifier_prefix(&prefix);
        let prefix_lower = name_prefix.to_ascii_lowercase();
        let start = offset.saturating_sub(prefix.len());
        let (line, character) = offset_to_position(&text, start);
        let end_pos = offset_to_position(&text, offset);

        let mut context_cols: Vec<String> = Vec::new();
        let mut objects: Vec<String> = Vec::new();
        let mut keywords: Vec<String> = Vec::new();
        let mut functions: Vec<String> = Vec::new();
        let mut prefetch: Option<(String, TableRef)> = None;

        {
            let state = self.app_state.read(cx);
            if let Some(tab) = state.tab(self.tab_id) {
                if let Some(conn_id) = tab.conn_id.as_deref() {
                    if let Some(entry) = state.entry(conn_id) {
                        let schema = tab
                            .schema
                            .as_deref()
                            .or(entry.cfg.database.as_deref());
                        let alias_map = alias_to_table_map(&text);

                        if let Some(q) = qualifier.as_deref() {
                            let table_name = alias_map
                                .get(&q.to_ascii_lowercase())
                                .cloned()
                                .unwrap_or_else(|| q.to_string());
                            if let Some(cols) =
                                entry.column_cache.get(schema, &table_name)
                            {
                                for c in cols {
                                    if c.to_ascii_lowercase().starts_with(&prefix_lower) {
                                        context_cols.push(c.to_string());
                                    }
                                }
                            } else {
                                prefetch = Some((
                                    conn_id.to_string(),
                                    TableRef::new(schema.map(str::to_string), table_name),
                                ));
                                // schema. 时退化到对象名
                                for (sch, kinds) in &entry.objects {
                                    if schema.is_some_and(|s| s != sch.as_str())
                                        && !sch.eq_ignore_ascii_case(q)
                                    {
                                        continue;
                                    }
                                    for names in kinds.values() {
                                        for name in names {
                                            if name.to_ascii_lowercase().starts_with(&prefix_lower)
                                            {
                                                objects.push(name.clone());
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            // 无 qualifier：结果列 + 缓存列（当前表）+ 对象名
                            if let Some(result) = &tab.result {
                                for col in &result.columns {
                                    if col.name.to_ascii_lowercase().starts_with(&prefix_lower) {
                                        context_cols.push(col.name.clone());
                                    }
                                }
                            }
                            if let Some(table) = &tab.table
                                && let Some(cols) = entry
                                    .column_cache
                                    .get(table.schema.as_deref().or(schema), &table.name)
                            {
                                for c in cols {
                                    if c.to_ascii_lowercase().starts_with(&prefix_lower) {
                                        context_cols.push(c.to_string());
                                    }
                                }
                            }
                            for (sch, kinds) in &entry.objects {
                                if schema.is_some_and(|s| s != sch.as_str()) {
                                    continue;
                                }
                                for names in kinds.values() {
                                    for name in names {
                                        if name.to_ascii_lowercase().starts_with(&prefix_lower) {
                                            objects.push(name.clone());
                                        }
                                    }
                                }
                            }
                        }

                        let fns = if entry.cfg.agent_id.is_some() {
                            common_sql_functions_generic()
                        } else {
                            common_sql_functions(entry.cfg.kind)
                        };
                        for f in fns {
                            if f.to_ascii_lowercase().starts_with(&prefix_lower) {
                                functions.push((*f).to_string());
                            }
                        }
                    }
                }
            }
        }

        if let Some((conn_id, table)) = prefetch {
            self.app_state.update(cx, |state, _| {
                state.prefetch_table_columns(&conn_id, self.tab_id, table);
            });
        }

        for k in SQL_KEYWORDS {
            if k.to_ascii_lowercase().starts_with(&prefix_lower) {
                keywords.push((*k).to_string());
            }
        }

        let mut labels = Vec::new();
        labels.append(&mut context_cols);
        labels.append(&mut objects);
        labels.append(&mut keywords);
        labels.append(&mut functions);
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
    let character = (offset - last) as u32;
    (line, character)
}

const SQL_KEYWORDS: &[&str] = &[
    "SELECT", "FROM", "WHERE", "AND", "OR", "NOT", "IN", "LIKE", "BETWEEN", "IS",
    "NULL", "AS", "JOIN", "LEFT", "RIGHT", "INNER", "OUTER", "FULL", "CROSS", "ON",
    "USING", "GROUP", "BY", "ORDER", "ASC", "DESC", "LIMIT", "OFFSET", "HAVING",
    "UNION", "ALL", "INSERT", "INTO", "VALUES", "UPDATE", "SET", "DELETE", "CREATE",
    "TABLE", "ALTER", "DROP", "INDEX", "VIEW", "DISTINCT", "CASE", "WHEN", "THEN",
    "ELSE", "END", "EXISTS", "WITH", "RECURSIVE", "TRUE", "FALSE", "BEGIN", "COMMIT",
    "ROLLBACK", "EXPLAIN", "ANALYZE",
];
