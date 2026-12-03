//! SQL 语句切分。
//!
//! 按分号切语句看起来是个 `split(';')` 的活，实际上分号会出现在：
//! 字符串字面量、带引号的标识符、行注释、块注释，以及 PostgreSQL 的美元引号里。
//! 切错的后果是把一条合法语句劈成两半，然后在服务端报一个看起来莫名其妙的语法错误。

use std::io::{self, BufRead, Read};

use crate::model::TableRef;

/// 从 `Read`/`BufRead` 流式切出 SQL 语句；只缓冲当前未完成的片段，不积累全文。
pub struct StatementReader<R> {
    reader: R,
    /// 尚未切完的文本（按字符）。
    pending: String,
    /// 未凑成完整 UTF-8 字符的尾部字节。
    byte_tail: Vec<u8>,
    bytes_read: u64,
    eof: bool,
    done: bool,
}

impl<R: Read> StatementReader<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            pending: String::new(),
            byte_tail: Vec::new(),
            bytes_read: 0,
            eof: false,
            done: false,
        }
    }

    /// 已从底层读取的字节数（含尚未切成语句的缓冲）。
    pub fn bytes_read(&self) -> u64 {
        self.bytes_read
    }

    /// 取出下一条非空语句；流结束且无剩余时返回 `Ok(None)`。
    pub fn next_statement(&mut self) -> io::Result<Option<String>> {
        if self.done {
            return Ok(None);
        }
        loop {
            if let Some(stmt) = take_complete_statement(&mut self.pending, self.eof) {
                return Ok(Some(stmt));
            }
            if self.eof {
                self.done = true;
                return Ok(None);
            }
            if !self.fill()? {
                // EOF：再试一次，把无分号的尾部语句吐出来
                if let Some(stmt) = take_complete_statement(&mut self.pending, true) {
                    return Ok(Some(stmt));
                }
                self.done = true;
                return Ok(None);
            }
        }
    }

    fn fill(&mut self) -> io::Result<bool> {
        let mut chunk = [0u8; 64 * 1024];
        let n = self.reader.read(&mut chunk)?;
        if n == 0 {
            self.eof = true;
            return Ok(false);
        }
        self.bytes_read += n as u64;
        self.byte_tail.extend_from_slice(&chunk[..n]);
        match String::from_utf8(std::mem::take(&mut self.byte_tail)) {
            Ok(text) => {
                self.pending.push_str(&text);
            }
            Err(err) => {
                let valid_upto = err.utf8_error().valid_up_to();
                let bytes = err.into_bytes();
                if valid_upto > 0 {
                    let ok = std::str::from_utf8(&bytes[..valid_upto]).unwrap();
                    self.pending.push_str(ok);
                }
                self.byte_tail = bytes[valid_upto..].to_vec();
                // 不完整序列只能出现在缓冲末尾；过长则判定为无效 UTF-8
                if self.byte_tail.len() > 4 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "SQL 文件包含无效的 UTF-8 序列",
                    ));
                }
            }
        }
        Ok(true)
    }
}

impl<R: BufRead> StatementReader<R> {
    /// 便于测试：从已缓冲的读取器构造。
    pub fn from_buf(reader: R) -> Self {
        Self::new(reader)
    }
}

/// 把脚本切成独立语句，去掉空语句与纯注释片段。
pub fn split_statements(sql: &str) -> Vec<String> {
    let mut reader = StatementReader::new(sql.as_bytes());
    let mut out = Vec::new();
    while let Some(stmt) = reader
        .next_statement()
        .expect("内存字节流不应产生 IO 错误")
    {
        out.push(stmt);
    }
    out
}

/// 从 `pending` 前端取出一条已完整的语句。
///
/// - `at_eof == false`：只在遇到语句级 `;` 时取出；缓冲末尾落在引号/注释中则返回 `None` 等待更多数据。
/// - `at_eof == true`：无 `;` 也吐出尾部非空语句（与历史 `split_statements` 行为一致）。
fn take_complete_statement(pending: &mut String, at_eof: bool) -> Option<String> {
    let bytes: Vec<char> = pending.chars().collect();
    let n = bytes.len();
    let mut current = String::new();
    let mut i = 0usize;

    while i < n {
        let c = bytes[i];

        // 行注释：-- 到行尾
        if c == '-' && i + 1 < n && bytes[i + 1] == '-' {
            while i < n && bytes[i] != '\n' {
                current.push(bytes[i]);
                i += 1;
            }
            continue;
        }
        if c == '-' && i + 1 >= n && !at_eof {
            return None;
        }

        // 块注释：/* ... */，PostgreSQL 支持嵌套
        if c == '/' && i + 1 < n && bytes[i + 1] == '*' {
            let mut depth = 0usize;
            while i < n {
                if bytes[i] == '/' && i + 1 < n && bytes[i + 1] == '*' {
                    depth += 1;
                    current.push('/');
                    current.push('*');
                    i += 2;
                    continue;
                }
                if bytes[i] == '*' && i + 1 < n && bytes[i + 1] == '/' {
                    depth -= 1;
                    current.push('*');
                    current.push('/');
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                    continue;
                }
                if i + 1 >= n && !at_eof {
                    // 可能卡在 `/` 或 `*` 上等待下一字节
                    return None;
                }
                current.push(bytes[i]);
                i += 1;
            }
            if !at_eof {
                // 未闭合的块注释
                let still_open = depth > 0;
                if still_open {
                    return None;
                }
            }
            continue;
        }
        if c == '/' && i + 1 >= n && !at_eof {
            return None;
        }

        // 单引号字符串：'' 表示一个引号
        if c == '\'' {
            current.push(c);
            i += 1;
            loop {
                if i >= n {
                    return if at_eof {
                        // 未闭合字符串：按现有行为继续扫描（把剩余当普通字符已不可能），
                        // 直接视为需要更多数据时已 EOF，结束本轮由尾部逻辑处理
                        break;
                    } else {
                        None
                    };
                }
                if bytes[i] == '\'' {
                    current.push('\'');
                    i += 1;
                    if i < n && bytes[i] == '\'' {
                        current.push('\'');
                        i += 1;
                        continue;
                    }
                    break;
                }
                current.push(bytes[i]);
                i += 1;
            }
            continue;
        }

        // 双引号标识符 / 反引号标识符：内部重复一次表示转义
        if c == '"' || c == '`' {
            let quote = c;
            current.push(c);
            i += 1;
            loop {
                if i >= n {
                    return if at_eof { break } else { None };
                }
                current.push(bytes[i]);
                if bytes[i] == quote {
                    i += 1;
                    if i < n && bytes[i] == quote {
                        current.push(bytes[i]);
                        i += 1;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            continue;
        }

        // 美元引号：$$ ... $$ 或 $tag$ ... $tag$
        if c == '$' {
            if i + 1 >= n && !at_eof {
                return None;
            }
            if let Some(tag) = dollar_tag(&bytes[i..]) {
                let tag_chars: Vec<char> = tag.chars().collect();
                // 标签可能跨过缓冲末尾：dollar_tag 在不完整时返回 None
                current.extend(tag_chars.iter());
                i += tag_chars.len();
                let mut closed = false;
                while i < n {
                    if bytes[i] == '$' {
                        let rest: String = bytes[i..].iter().take(tag_chars.len()).collect();
                        if rest.len() < tag_chars.len() && !at_eof {
                            return None;
                        }
                        if rest == tag {
                            current.push_str(&tag);
                            i += tag_chars.len();
                            closed = true;
                            break;
                        }
                    }
                    current.push(bytes[i]);
                    i += 1;
                }
                if !closed && !at_eof {
                    return None;
                }
                continue;
            }
            // `$` 后不是合法标签：可能标签还不完整
            if !at_eof && looks_like_incomplete_dollar_tag(&bytes[i..]) {
                return None;
            }
        }

        if c == ';' {
            let end = i + 1; // 吃掉分号
            let trimmed = current.trim().to_string();
            // 从 pending 去掉已消费的字符
            let consumed: String = bytes[..end].iter().collect();
            pending.drain(..consumed.len());
            if !trimmed.is_empty() && !is_only_comments(&trimmed) {
                return Some(trimmed);
            }
            // 空语句：继续从新的 pending 找下一条
            return take_complete_statement(pending, at_eof);
        }

        current.push(c);
        i += 1;
    }

    if at_eof {
        let trimmed = current.trim().to_string();
        pending.clear();
        if !trimmed.is_empty() && !is_only_comments(&trimmed) {
            return Some(trimmed);
        }
    }
    None
}

/// `$` 开头但缓冲可能还没收齐标签结束的 `$`。
fn looks_like_incomplete_dollar_tag(rest: &[char]) -> bool {
    if rest.first() != Some(&'$') {
        return false;
    }
    let mut i = 1;
    while i < rest.len() {
        let c = rest[i];
        if c == '$' {
            return false; // 完整标签（或 `$$`），交给 dollar_tag
        }
        let ok = c.is_ascii_alphabetic() || c == '_' || (i > 1 && c.is_ascii_digit());
        if !ok {
            return false;
        }
        i += 1;
    }
    true // 一直合法但没遇到结束 `$`
}

/// `$tag$` 形式：`$` + 可选标识符 + `$`。返回完整标记（含两个 `$`）。
fn dollar_tag(rest: &[char]) -> Option<String> {
    if rest.first() != Some(&'$') {
        return None;
    }
    let mut i = 1;
    while i < rest.len() {
        let c = rest[i];
        if c == '$' {
            return Some(rest[..=i].iter().collect());
        }
        // 标签只允许字母、数字、下划线，且不能以数字开头
        let ok = c.is_ascii_alphabetic() || c == '_' || (i > 1 && c.is_ascii_digit());
        if !ok {
            return None;
        }
        i += 1;
    }
    None
}

fn is_only_comments(text: &str) -> bool {
    text.lines().all(|line| {
        let t = line.trim();
        t.is_empty() || t.starts_with("--")
    })
}

/// 若语句是可安全回写的「单表 SELECT」，返回该表；否则 `None`。
///
/// 接受：`SELECT … FROM schema.table [AS alias] [WHERE/ORDER/LIMIT…]`
/// 拒绝：JOIN、多表逗号、子查询 FROM、UNION/CTE、非 SELECT。
pub fn editable_relation(sql: &str) -> Option<TableRef> {
    let chars: Vec<char> = sql.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut depth = 0i32;
    let mut saw_select = false;
    let mut saw_with = false;
    let mut from_after: Option<usize> = None;

    while i < n {
        let c = chars[i];

        if c.is_whitespace() {
            i += 1;
            continue;
        }

        if c == '-' && i + 1 < n && chars[i + 1] == '-' {
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }

        if c == '/' && i + 1 < n && chars[i + 1] == '*' {
            let mut depth_c = 0usize;
            while i < n {
                if chars[i] == '/' && i + 1 < n && chars[i + 1] == '*' {
                    depth_c += 1;
                    i += 2;
                    continue;
                }
                if chars[i] == '*' && i + 1 < n && chars[i + 1] == '/' {
                    depth_c = depth_c.saturating_sub(1);
                    i += 2;
                    if depth_c == 0 {
                        break;
                    }
                    continue;
                }
                i += 1;
            }
            continue;
        }

        if c == '\'' {
            i += 1;
            while i < n {
                if chars[i] == '\'' {
                    i += 1;
                    if i < n && chars[i] == '\'' {
                        i += 1;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            continue;
        }

        if c == '"' || c == '`' {
            let q = c;
            i += 1;
            while i < n {
                if chars[i] == q {
                    i += 1;
                    if i < n && chars[i] == q {
                        i += 1;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            continue;
        }

        if c == '$' {
            if let Some(tag) = dollar_tag(&chars[i..]) {
                let tag_len = tag.chars().count();
                i += tag_len;
                while i < n {
                    if chars[i] == '$' {
                        let rest: String = chars[i..].iter().take(tag_len).collect();
                        if rest == tag {
                            i += tag_len;
                            break;
                        }
                    }
                    i += 1;
                }
                continue;
            }
        }

        if c == '(' {
            depth += 1;
            i += 1;
            continue;
        }
        if c == ')' {
            depth -= 1;
            i += 1;
            continue;
        }

        if depth == 0 && (c.is_ascii_alphabetic() || c == '_') {
            let start = i;
            i += 1;
            while i < n && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect::<String>().to_ascii_lowercase();
            match word.as_str() {
                "with" if !saw_select => saw_with = true,
                "select" => saw_select = true,
                "from" => {
                    if from_after.is_some() {
                        return None;
                    }
                    from_after = Some(i);
                }
                "join" | "union" | "intersect" | "except" => return None,
                "update" | "insert" | "delete" | "replace" if !saw_select => return None,
                _ => {}
            }
            continue;
        }

        i += 1;
    }

    if saw_with || !saw_select {
        return None;
    }
    let mut pos = from_after?;
    skip_ws_and_comments(&chars, &mut pos);
    if pos >= n || chars[pos] == '(' {
        return None;
    }

    let (schema_or_name, next) = parse_ident(&chars, pos)?;
    pos = next;
    skip_ws_and_comments(&chars, &mut pos);

    let (schema, name) = if pos < n && chars[pos] == '.' {
        pos += 1;
        skip_ws_and_comments(&chars, &mut pos);
        let (name, next) = parse_ident(&chars, pos)?;
        pos = next;
        (Some(schema_or_name), name)
    } else {
        (None, schema_or_name)
    };

    skip_ws_and_comments(&chars, &mut pos);
    if pos < n {
        if chars[pos] == ',' {
            return None;
        }
        if let Some((word, next)) = peek_word(&chars, pos) {
            let w = word.to_ascii_lowercase();
            if matches!(
                w.as_str(),
                "where"
                    | "group"
                    | "order"
                    | "having"
                    | "limit"
                    | "offset"
                    | "fetch"
                    | "for"
                    | "window"
                    | "union"
                    | "intersect"
                    | "except"
            ) {
                // 子句开始，单表成立
            } else if w == "as" {
                pos = next;
                skip_ws_and_comments(&chars, &mut pos);
                let (_, after_alias) = parse_ident(&chars, pos)?;
                pos = after_alias;
                skip_ws_and_comments(&chars, &mut pos);
                if pos < n && chars[pos] == ',' {
                    return None;
                }
            } else if is_sql_ident_start(chars[pos]) {
                // 裸别名
                let (_, after_alias) = parse_ident(&chars, pos)?;
                pos = after_alias;
                skip_ws_and_comments(&chars, &mut pos);
                if pos < n && chars[pos] == ',' {
                    return None;
                }
            } else if chars[pos] != ';' {
                // 其它符号（如结束）以外的意外 token：保守拒绝
                // 例如 `FROM t JOIN` 已在上面 join 扫描拦住；这里兜底
            }
        }
    }

    // 再扫一遍剩余顶层：禁止逗号开第二张表、禁止迟到的 JOIN
    let mut depth = 0i32;
    let mut j = pos;
    while j < n {
        let c = chars[j];
        if c.is_whitespace() {
            j += 1;
            continue;
        }
        if c == '-' && j + 1 < n && chars[j + 1] == '-' {
            while j < n && chars[j] != '\n' {
                j += 1;
            }
            continue;
        }
        if c == '/' && j + 1 < n && chars[j + 1] == '*' {
            j += 2;
            while j + 1 < n && !(chars[j] == '*' && chars[j + 1] == '/') {
                j += 1;
            }
            j = (j + 2).min(n);
            continue;
        }
        if c == '\'' {
            j += 1;
            while j < n {
                if chars[j] == '\'' {
                    j += 1;
                    if j < n && chars[j] == '\'' {
                        j += 1;
                        continue;
                    }
                    break;
                }
                j += 1;
            }
            continue;
        }
        if c == '"' || c == '`' {
            let q = c;
            j += 1;
            while j < n {
                if chars[j] == q {
                    j += 1;
                    if j < n && chars[j] == q {
                        j += 1;
                        continue;
                    }
                    break;
                }
                j += 1;
            }
            continue;
        }
        if c == '(' {
            depth += 1;
            j += 1;
            continue;
        }
        if c == ')' {
            depth -= 1;
            j += 1;
            continue;
        }
        if depth == 0 && c == ',' {
            return None;
        }
        if depth == 0 && (c.is_ascii_alphabetic() || c == '_') {
            let start = j;
            j += 1;
            while j < n && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let word: String = chars[start..j].iter().collect::<String>().to_ascii_lowercase();
            if matches!(word.as_str(), "join" | "union" | "intersect" | "except") {
                return None;
            }
            continue;
        }
        j += 1;
    }

    Some(TableRef::new(schema, name))
}

fn is_sql_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == '"' || c == '`'
}

fn skip_ws_and_comments(chars: &[char], pos: &mut usize) {
    let n = chars.len();
    while *pos < n {
        let c = chars[*pos];
        if c.is_whitespace() {
            *pos += 1;
            continue;
        }
        if c == '-' && *pos + 1 < n && chars[*pos + 1] == '-' {
            while *pos < n && chars[*pos] != '\n' {
                *pos += 1;
            }
            continue;
        }
        if c == '/' && *pos + 1 < n && chars[*pos + 1] == '*' {
            *pos += 2;
            while *pos + 1 < n && !(chars[*pos] == '*' && chars[*pos + 1] == '/') {
                *pos += 1;
            }
            *pos = (*pos + 2).min(n);
            continue;
        }
        break;
    }
}

fn parse_ident(chars: &[char], mut pos: usize) -> Option<(String, usize)> {
    let n = chars.len();
    if pos >= n {
        return None;
    }
    let c = chars[pos];
    if c == '"' || c == '`' {
        let q = c;
        pos += 1;
        let mut out = String::new();
        while pos < n {
            if chars[pos] == q {
                pos += 1;
                if pos < n && chars[pos] == q {
                    out.push(q);
                    pos += 1;
                    continue;
                }
                return Some((out, pos));
            }
            out.push(chars[pos]);
            pos += 1;
        }
        return None;
    }
    if !(c.is_ascii_alphabetic() || c == '_') {
        return None;
    }
    let start = pos;
    pos += 1;
    while pos < n && (chars[pos].is_ascii_alphanumeric() || chars[pos] == '_') {
        pos += 1;
    }
    Some((chars[start..pos].iter().collect(), pos))
}

fn peek_word(chars: &[char], pos: usize) -> Option<(String, usize)> {
    let n = chars.len();
    if pos >= n || !(chars[pos].is_ascii_alphabetic() || chars[pos] == '_') {
        return None;
    }
    let start = pos;
    let mut i = pos + 1;
    while i < n && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
        i += 1;
    }
    Some((chars[start..i].iter().collect(), i))
}

/// 把关系名位置上的保留字自动加上标识符引号。
///
/// 只处理 `FROM` / `JOIN` / `INTO` / `UPDATE` / `TABLE` 后的裸标识符（含 `schema.table`），
/// 不改写 `ORDER BY` 这类关键字用法，也不动字符串/注释/已加引号的标识符。
pub fn quote_reserved_relations(sql: &str, quote: char) -> String {
    let bytes: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len() + 8);
    let mut i = 0usize;
    let n = bytes.len();
    let mut expect_relation = false;

    while i < n {
        let c = bytes[i];

        if c == '-' && i + 1 < n && bytes[i + 1] == '-' {
            while i < n && bytes[i] != '\n' {
                out.push(bytes[i]);
                i += 1;
            }
            continue;
        }

        if c == '/' && i + 1 < n && bytes[i + 1] == '*' {
            let mut depth = 0usize;
            while i < n {
                if bytes[i] == '/' && i + 1 < n && bytes[i + 1] == '*' {
                    depth += 1;
                    out.push('/');
                    out.push('*');
                    i += 2;
                    continue;
                }
                if bytes[i] == '*' && i + 1 < n && bytes[i + 1] == '/' {
                    depth -= 1;
                    out.push('*');
                    out.push('/');
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                    continue;
                }
                out.push(bytes[i]);
                i += 1;
            }
            continue;
        }

        if c == '\'' {
            out.push(c);
            i += 1;
            while i < n {
                out.push(bytes[i]);
                if bytes[i] == '\'' {
                    i += 1;
                    if i < n && bytes[i] == '\'' {
                        out.push('\'');
                        i += 1;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            continue;
        }

        if c == '"' || c == '`' {
            let q = c;
            out.push(c);
            i += 1;
            while i < n {
                out.push(bytes[i]);
                if bytes[i] == q {
                    i += 1;
                    if i < n && bytes[i] == q {
                        out.push(bytes[i]);
                        i += 1;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            if expect_relation {
                let mut j = i;
                while j < n && bytes[j].is_whitespace() {
                    j += 1;
                }
                expect_relation = j < n && bytes[j] == '.';
            }
            continue;
        }

        if c == '$' {
            if let Some(tag) = dollar_tag(&bytes[i..]) {
                let tag_chars: Vec<char> = tag.chars().collect();
                out.extend(tag_chars.iter());
                i += tag_chars.len();
                while i < n {
                    if bytes[i] == '$' {
                        let rest: String = bytes[i..].iter().take(tag_chars.len()).collect();
                        if rest == tag {
                            out.push_str(&tag);
                            i += tag_chars.len();
                            break;
                        }
                    }
                    out.push(bytes[i]);
                    i += 1;
                }
                continue;
            }
        }

        if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            i += 1;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == '_') {
                i += 1;
            }
            let word: String = bytes[start..i].iter().collect();
            let lower = word.to_ascii_lowercase();
            if expect_relation {
                if is_sql_reserved(&lower) {
                    out.push(quote);
                    out.push_str(&word.replace(quote, &format!("{quote}{quote}")));
                    out.push(quote);
                } else {
                    out.push_str(&word);
                }
                // schema.table：点号后继续期望关系段
                let mut j = i;
                while j < n && bytes[j].is_whitespace() {
                    j += 1;
                }
                if j < n && bytes[j] == '.' {
                    expect_relation = true;
                } else {
                    expect_relation = false;
                }
            } else {
                out.push_str(&word);
                if is_relation_introducer(&lower) {
                    expect_relation = true;
                }
            }
            continue;
        }

        out.push(c);
        i += 1;
    }
    out
}

fn is_relation_introducer(word: &str) -> bool {
    matches!(word, "from" | "join" | "into" | "update" | "table")
}

fn is_sql_reserved(word: &str) -> bool {
    // 覆盖常见会撞表名的保留字；只在关系名位置才引用，避免误伤 ORDER BY。
    matches!(
        word,
        "add"
            | "all"
            | "alter"
            | "analyze"
            | "and"
            | "as"
            | "asc"
            | "between"
            | "by"
            | "case"
            | "check"
            | "column"
            | "create"
            | "cross"
            | "current_date"
            | "current_time"
            | "current_timestamp"
            | "database"
            | "default"
            | "delete"
            | "desc"
            | "describe"
            | "distinct"
            | "drop"
            | "else"
            | "exists"
            | "false"
            | "for"
            | "from"
            | "full"
            | "group"
            | "having"
            | "in"
            | "index"
            | "inner"
            | "insert"
            | "into"
            | "is"
            | "join"
            | "key"
            | "left"
            | "like"
            | "limit"
            | "lock"
            | "match"
            | "natural"
            | "not"
            | "null"
            | "on"
            | "or"
            | "order"
            | "outer"
            | "primary"
            | "procedure"
            | "range"
            | "right"
            | "select"
            | "set"
            | "show"
            | "table"
            | "then"
            | "true"
            | "union"
            | "unique"
            | "update"
            | "use"
            | "user"
            | "using"
            | "values"
            | "when"
            | "where"
            | "with"
            | "xor"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_on_plain_semicolons() {
        let stmts = split_statements("SELECT 1; SELECT 2;");
        assert_eq!(stmts, vec!["SELECT 1", "SELECT 2"]);
    }

    #[test]
    fn keeps_semicolon_inside_string_literal() {
        let stmts = split_statements("INSERT INTO t VALUES ('a;b'); SELECT 1");
        assert_eq!(stmts.len(), 2);
        assert!(stmts[0].contains("'a;b'"), "实际: {:?}", stmts);
    }

    #[test]
    fn escaped_quote_inside_string() {
        let stmts = split_statements("SELECT 'it''s; fine'; SELECT 2");
        assert_eq!(stmts.len(), 2, "实际: {stmts:?}");
        assert!(stmts[0].contains("it''s; fine"));
    }

    #[test]
    fn keeps_semicolon_inside_comments() {
        let stmts = split_statements("SELECT 1 -- a; b\n; SELECT 2");
        assert_eq!(stmts.len(), 2, "实际: {stmts:?}");
    }

    #[test]
    fn keeps_semicolon_inside_block_comment() {
        let stmts = split_statements("SELECT 1 /* a; b */; SELECT 2");
        assert_eq!(stmts.len(), 2, "实际: {stmts:?}");
    }

    #[test]
    fn nested_block_comments_are_handled() {
        let stmts = split_statements("SELECT 1 /* outer /* inner; */ still */; SELECT 2");
        assert_eq!(stmts.len(), 2, "实际: {stmts:?}");
    }

    #[test]
    fn dollar_quoted_body_is_one_statement() {
        let sql = "CREATE FUNCTION f() RETURNS int AS $$ SELECT 1; $$ LANGUAGE sql; SELECT 2";
        let stmts = split_statements(sql);
        assert_eq!(stmts.len(), 2, "实际: {stmts:?}");
        assert!(stmts[0].contains("SELECT 1;"));
    }

    #[test]
    fn tagged_dollar_quote_is_handled() {
        let sql = "DO $body$ BEGIN PERFORM 1; END $body$; SELECT 3";
        let stmts = split_statements(sql);
        assert_eq!(stmts.len(), 2, "实际: {stmts:?}");
    }

    #[test]
    fn quoted_identifier_may_contain_semicolon() {
        let stmts = split_statements("SELECT * FROM \"weird;name\"; SELECT 2");
        assert_eq!(stmts.len(), 2, "实际: {stmts:?}");
    }

    #[test]
    fn trailing_semicolon_and_blank_input_are_ignored() {
        assert_eq!(split_statements("SELECT 1;"), vec!["SELECT 1"]);
        assert!(split_statements("   ").is_empty());
        assert!(split_statements("-- just a comment").is_empty());
    }

    #[test]
    fn empty_statements_between_semicolons_are_dropped() {
        let stmts = split_statements("SELECT 1;;; SELECT 2;");
        assert_eq!(stmts, vec!["SELECT 1", "SELECT 2"]);
    }

    #[test]
    fn streaming_matches_split_statements_across_tiny_chunks() {
        let sql = "SELECT 1; SELECT 'a;b'; SELECT 3 /* x; */ ; SELECT 4";
        let expected = split_statements(sql);
        // 每次只喂 1 字节，逼出跨块边界
        let cursor = std::io::Cursor::new(sql.as_bytes());
        let limited = ChunkedRead { inner: cursor, chunk: 1 };
        let mut reader = StatementReader::new(limited);
        let mut got = Vec::new();
        while let Some(stmt) = reader.next_statement().unwrap() {
            got.push(stmt);
        }
        assert_eq!(got, expected);
        assert_eq!(reader.bytes_read(), sql.len() as u64);
    }

    #[test]
    fn streaming_dollar_quote_across_chunks() {
        let sql = "DO $body$ BEGIN PERFORM 1; END $body$; SELECT 3";
        let expected = split_statements(sql);
        let limited = ChunkedRead {
            inner: std::io::Cursor::new(sql.as_bytes()),
            chunk: 3,
        };
        let mut reader = StatementReader::new(limited);
        let mut got = Vec::new();
        while let Some(stmt) = reader.next_statement().unwrap() {
            got.push(stmt);
        }
        assert_eq!(got, expected);
    }

    struct ChunkedRead<R> {
        inner: R,
        chunk: usize,
    }

    impl<R: Read> Read for ChunkedRead<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.chunk.min(buf.len());
            self.inner.read(&mut buf[..n])
        }
    }

    #[test]
    fn quotes_reserved_table_after_from() {
        assert_eq!(
            quote_reserved_relations("select * from order", '`'),
            "select * from `order`"
        );
        assert_eq!(
            quote_reserved_relations("SELECT * FROM \"order\"", '"'),
            "SELECT * FROM \"order\""
        );
    }

    #[test]
    fn quotes_reserved_in_schema_qualified_name() {
        assert_eq!(
            quote_reserved_relations("select * from hishop.order", '`'),
            "select * from hishop.`order`"
        );
    }

    #[test]
    fn leaves_order_by_untouched() {
        let sql = "select * from t order by id";
        assert_eq!(quote_reserved_relations(sql, '`'), sql);
    }

    #[test]
    fn does_not_quote_where_after_reserved_table() {
        assert_eq!(
            quote_reserved_relations("select * from order where id = 1", '`'),
            "select * from `order` where id = 1"
        );
    }

    #[test]
    fn quotes_after_join_and_update() {
        assert_eq!(
            quote_reserved_relations("select * from t join `group` g on 1=1", '`'),
            "select * from t join `group` g on 1=1"
        );
        assert_eq!(
            quote_reserved_relations("update user set name=1", '`'),
            "update `user` set name=1"
        );
        assert_eq!(
            quote_reserved_relations("insert into order values (1)", '`'),
            "insert into `order` values (1)"
        );
    }

    #[test]
    fn editable_relation_accepts_simple_select() {
        assert_eq!(
            editable_relation("SELECT * FROM users"),
            Some(TableRef::new(None, "users"))
        );
        assert_eq!(
            editable_relation("select id, name from `db`.`users` where id > 1 limit 10"),
            Some(TableRef::new(Some("db".into()), "users"))
        );
        assert_eq!(
            editable_relation("SELECT * FROM \"public\".\"t\" AS x ORDER BY 1"),
            Some(TableRef::new(Some("public".into()), "t"))
        );
    }

    #[test]
    fn editable_relation_rejects_join_and_subquery() {
        assert!(editable_relation("SELECT * FROM a JOIN b ON 1=1").is_none());
        assert!(editable_relation("SELECT * FROM a, b").is_none());
        assert!(editable_relation("SELECT * FROM (SELECT 1) t").is_none());
        assert!(editable_relation("WITH c AS (SELECT 1) SELECT * FROM c").is_none());
        assert!(editable_relation("UPDATE users SET name=1").is_none());
    }
}
