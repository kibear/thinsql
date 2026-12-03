//! 轻量 SQL 格式化：关键字换行 + 基础缩进，不追求完美方言语义。

const KEYWORDS_BREAK_BEFORE: &[&str] = &[
    "SELECT", "FROM", "WHERE", "JOIN", "INNER", "LEFT", "RIGHT", "FULL", "CROSS",
    "ON", "GROUP", "ORDER", "HAVING", "LIMIT", "OFFSET", "UNION", "EXCEPT",
    "INTERSECT", "INSERT", "UPDATE", "DELETE", "SET", "VALUES", "RETURNING",
    "WITH", "AND", "OR",
];

/// 把单行/混乱空白的 SQL 整理成可读多行。已有换行时尽量保留结构。
pub fn format_sql(sql: &str) -> String {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // 已有多行且行数≥3：只做行尾空白整理，避免破坏用户手工排版。
    let line_count = trimmed.lines().filter(|l| !l.trim().is_empty()).count();
    if line_count >= 3 {
        return trimmed
            .lines()
            .map(|l| l.trim_end())
            .collect::<Vec<_>>()
            .join("\n");
    }

    let tokens = tokenize(trimmed);
    let mut out = String::new();
    let mut depth = 0i32;
    let mut i = 0;
    while i < tokens.len() {
        let tok = &tokens[i];
        let upper = tok.to_ascii_uppercase();
        let break_before = KEYWORDS_BREAK_BEFORE.iter().any(|k| *k == upper)
            && !out.is_empty()
            && !out.ends_with('(')
            && !out.ends_with(' ');

        if break_before {
            out.push('\n');
            for _ in 0..depth.max(0) {
                out.push_str("  ");
            }
        } else if !out.is_empty()
            && !matches!(tok.as_str(), "," | ")" | ";")
            && !out.ends_with('(')
            && !out.ends_with(' ')
            && !out.ends_with('\n')
        {
            out.push(' ');
        }

        if tok == "(" {
            depth += 1;
        } else if tok == ")" {
            depth = depth.saturating_sub(1);
        }

        out.push_str(tok);
        if tok == "," {
            out.push('\n');
            for _ in 0..depth.max(0) {
                out.push_str("  ");
            }
        }
        i += 1;
    }
    out
}

fn tokenize(sql: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = sql.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_whitespace() {
            continue;
        }
        if ch == '\'' || ch == '"' || ch == '`' {
            let quote = ch;
            let mut lit = String::from(ch);
            while let Some(c) = chars.next() {
                lit.push(c);
                if c == quote {
                    if chars.peek() == Some(&quote) {
                        lit.push(chars.next().unwrap());
                        continue;
                    }
                    break;
                }
            }
            tokens.push(lit);
            continue;
        }
        if ch == '-' && chars.peek() == Some(&'-') {
            let mut comment = String::from("--");
            chars.next();
            for c in chars.by_ref() {
                if c == '\n' {
                    break;
                }
                comment.push(c);
            }
            tokens.push(comment);
            continue;
        }
        if matches!(ch, '(' | ')' | ',' | ';') {
            tokens.push(ch.to_string());
            continue;
        }
        let mut word = String::from(ch);
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() || matches!(c, '(' | ')' | ',' | ';' | '\'' | '"' | '`') {
                break;
            }
            if c == '-' && word.is_empty() {
                break;
            }
            word.push(chars.next().unwrap());
        }
        tokens.push(word);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_simple_select() {
        let out = format_sql("select a, b from t where x = 1");
        assert!(out.contains("\n"), "{out}");
        assert!(out.to_ascii_uppercase().contains("FROM"), "{out}");
        assert!(out.to_ascii_uppercase().contains("WHERE"), "{out}");
    }

    #[test]
    fn empty_stays_empty() {
        assert_eq!(format_sql("  "), "");
    }
}
