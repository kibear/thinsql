//! SQL 补全用的轻量上下文解析（无完整 parser）。

use std::collections::HashMap;

/// 从 SQL 中扫描 `FROM` / `JOIN` 后的 `table [AS] alias`。
/// 返回 `(table_name, alias_or_table)`；无别名时 alias 等于表名。
pub fn parse_table_aliases(sql: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let upper = sql.to_ascii_uppercase();
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < upper.len() {
        let rest = &upper[i..];
        let keyword = if rest.starts_with("FROM")
            && boundary_before(&upper, i)
            && boundary_after(&upper, i + 4)
        {
            Some(4)
        } else if rest.starts_with("JOIN")
            && boundary_before(&upper, i)
            && boundary_after(&upper, i + 4)
        {
            Some(4)
        } else {
            None
        };
        if let Some(kw_len) = keyword {
            i += kw_len;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let (table, next) = read_ident(sql, i);
            i = next;
            if table.is_empty() {
                continue;
            }
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let mut alias = table.clone();
            if i + 2 <= upper.len()
                && upper[i..].starts_with("AS")
                && boundary_after(&upper, i + 2)
            {
                i += 2;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                let (a, next) = read_ident(sql, i);
                i = next;
                if !a.is_empty() {
                    alias = a;
                }
            } else {
                let (maybe, next) = read_ident(sql, i);
                if !maybe.is_empty() && !is_sql_keyword(&maybe) {
                    alias = maybe;
                    i = next;
                }
            }
            out.push((table, alias));
            continue;
        }
        i += 1;
    }
    out
}

/// 把 qualifier（别名或表名）解析成真实表名。
pub fn resolve_qualifier(sql: &str, qualifier: &str) -> Option<String> {
    let q = strip_quotes(qualifier);
    let q_lower = q.to_ascii_lowercase();
    for (table, alias) in parse_table_aliases(sql) {
        if alias.eq_ignore_ascii_case(&q_lower) || table.eq_ignore_ascii_case(&q_lower) {
            return Some(strip_quotes(&table));
        }
    }
    Some(q)
}

/// 拆分补全前缀：`u.id` → (`Some("u")`, `"id"`)；`id` → (`None`, `"id"`)。
pub fn split_qualifier_prefix(prefix: &str) -> (Option<String>, String) {
    if let Some((left, right)) = prefix.rsplit_once('.') {
        (Some(left.to_string()), right.to_string())
    } else {
        (None, prefix.to_string())
    }
}

/// alias → table 映射，便于补全。
pub fn alias_to_table_map(sql: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for (table, alias) in parse_table_aliases(sql) {
        map.insert(alias.to_ascii_lowercase(), strip_quotes(&table));
        map.insert(table.to_ascii_lowercase(), strip_quotes(&table));
    }
    map
}

fn boundary_before(upper: &str, i: usize) -> bool {
    i == 0
        || !upper.as_bytes()[i - 1].is_ascii_alphanumeric() && upper.as_bytes()[i - 1] != b'_'
}

fn boundary_after(upper: &str, end: usize) -> bool {
    end >= upper.len()
        || !upper.as_bytes()[end].is_ascii_alphanumeric() && upper.as_bytes()[end] != b'_'
}

fn read_ident(sql: &str, start: usize) -> (String, usize) {
    let bytes = sql.as_bytes();
    if start >= bytes.len() {
        return (String::new(), start);
    }
    let quote = match bytes[start] {
        b'`' | b'"' | b'[' => Some(bytes[start]),
        _ => None,
    };
    if let Some(q) = quote {
        let close = if q == b'[' { b']' } else { q };
        let mut i = start + 1;
        while i < bytes.len() && bytes[i] != close {
            i += 1;
        }
        let name = sql[start + 1..i].to_string();
        if i < bytes.len() {
            i += 1;
        }
        // schema.table
        if i < bytes.len() && bytes[i] == b'.' {
            let (rest, next) = read_ident(sql, i + 1);
            if !rest.is_empty() {
                return (rest, next);
            }
        }
        return (name, i);
    }
    let mut i = start;
    while i < bytes.len() {
        let ch = bytes[i];
        if ch.is_ascii_alphanumeric() || ch == b'_' || ch == b'.' {
            i += 1;
        } else {
            break;
        }
    }
    let raw = &sql[start..i];
    // 只要最后一段作为表名（schema.table → table）
    let name = raw
        .rsplit_once('.')
        .map(|(_, t)| t.to_string())
        .unwrap_or_else(|| raw.to_string());
    (name, i)
}

fn strip_quotes(name: &str) -> String {
    let t = name.trim();
    if t.len() >= 2 {
        let b = t.as_bytes();
        if (b[0] == b'`' && b[t.len() - 1] == b'`')
            || (b[0] == b'"' && b[t.len() - 1] == b'"')
            || (b[0] == b'[' && b[t.len() - 1] == b']')
        {
            return t[1..t.len() - 1].to_string();
        }
    }
    t.to_string()
}

fn is_sql_keyword(word: &str) -> bool {
    matches!(
        word.to_ascii_uppercase().as_str(),
        "ON" | "WHERE" | "AND" | "OR" | "LEFT" | "RIGHT" | "INNER" | "OUTER" | "CROSS"
            | "FULL" | "JOIN" | "SET" | "LIMIT" | "ORDER" | "GROUP" | "HAVING" | "UNION"
            | "INTO" | "VALUES" | "SELECT" | "FROM" | "AS" | "USING"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_from_and_join_aliases() {
        let pairs = parse_table_aliases("SELECT * FROM users u JOIN orders o ON u.id = o.uid");
        assert!(pairs.iter().any(|(t, a)| t == "users" && a == "u"));
        assert!(pairs.iter().any(|(t, a)| t == "orders" && a == "o"));
    }

    #[test]
    fn resolve_alias_to_table() {
        let sql = "SELECT * FROM users u";
        assert_eq!(resolve_qualifier(sql, "u").as_deref(), Some("users"));
        assert_eq!(resolve_qualifier(sql, "users").as_deref(), Some("users"));
    }

    #[test]
    fn split_qualifier_prefix_works() {
        assert_eq!(
            split_qualifier_prefix("u.id"),
            (Some("u".into()), "id".into())
        );
        assert_eq!(split_qualifier_prefix("id"), (None, "id".into()));
    }
}
