//! 全局 / 工作区快捷键对应的 GPUI actions。

use gpui_kit::*;

actions!(
    thinsql,
    [
        RunQuery,
        RunAllQueries,
        CancelQuery,
        SaveQuery,
        NewQuery,
        FormatSql,
        ExplainAnalyze,
        StructureCancelForm,
        StructureDeleteSelected,
    ]
);

pub const WORKSPACE_CONTEXT: &str = "ThinSqlWorkspace";
pub const SHELL_CONTEXT: &str = "ThinSqlShell";
pub const STRUCTURE_CONTEXT: &str = "ThinSqlStructure";

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-enter", RunQuery, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new("cmd-shift-enter", RunAllQueries, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new("escape", CancelQuery, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new("cmd-s", SaveQuery, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new("cmd-shift-f", FormatSql, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new("cmd-shift-e", ExplainAnalyze, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new("cmd-n", NewQuery, Some(SHELL_CONTEXT)),
        KeyBinding::new("escape", StructureCancelForm, Some(STRUCTURE_CONTEXT)),
        KeyBinding::new("delete", StructureDeleteSelected, Some(STRUCTURE_CONTEXT)),
        KeyBinding::new("backspace", StructureDeleteSelected, Some(STRUCTURE_CONTEXT)),
    ]);
}
