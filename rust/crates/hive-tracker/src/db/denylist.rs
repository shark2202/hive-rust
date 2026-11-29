//! The tracker SQL denylist and statement splitter.
//!
//! Trace: DATA-05. Parity: `framework/host/tracker_db.py`
//! (`_strip_strings_and_comments`, `_split_statements`, `_effective_statement`,
//! `_referenced_tables_for_mutation`, `validate_sql`).
//!
//! The denylist is intentionally small: the queen has raw-SQL DDL freedom, and
//! only the security perimeter (`ATTACH`/`DETACH`/`PRAGMA`/`VACUUM`/`REINDEX`/
//! `load_extension`) and the framework-owned `_*` namespace are blocked.

use thiserror::Error;

/// Cap on statements per `execute_sql` call.
pub const MAX_STATEMENTS_PER_CALL: usize = 20;
/// Tables in this namespace are framework-owned.
pub const PROTECTED_PREFIX: char = '_';

const DENIED_LEADING_KEYWORDS: [&str; 5] = ["ATTACH", "DETACH", "PRAGMA", "VACUUM", "REINDEX"];
const DENIED_FUNCTIONS: [&str; 1] = ["load_extension"];
const MUTATING_KEYWORDS: [&str; 8] = [
    "CREATE", "ALTER", "DROP", "INSERT", "UPDATE", "DELETE", "REPLACE", "TRUNCATE",
];
const WITH_MAIN_VERBS: [&str; 6] = ["SELECT", "VALUES", "INSERT", "UPDATE", "DELETE", "REPLACE"];
const IDENTIFIER_TRIM: [char; 8] = ['`', '"', '[', ']', '(', ')', ',', ';'];

/// Raised when SQL is rejected by the denylist before execution.
#[derive(Clone, Debug, Error)]
#[error("{message}")]
pub struct DenylistError {
    /// The exact rejection message (kept observable).
    pub message: String,
}

impl DenylistError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// True when `name` is in the framework-owned `_*` namespace.
pub fn is_protected_table(name: &str) -> bool {
    name.starts_with(PROTECTED_PREFIX)
}

/// Raise [`DenylistError`] if `sql` violates tracker policy.
///
/// The whole script is accepted or rejected atomically; no statement runs when
/// any part is denied.
pub fn validate_sql(sql: &str) -> Result<(), DenylistError> {
    if sql.trim().is_empty() {
        return Err(DenylistError::new("empty SQL"));
    }

    let statements = split_statements(sql);
    if statements.is_empty() {
        return Err(DenylistError::new("no executable statements"));
    }
    if statements.len() > MAX_STATEMENTS_PER_CALL {
        return Err(DenylistError::new(format!(
            "too many statements: {} > {MAX_STATEMENTS_PER_CALL}",
            statements.len()
        )));
    }

    // Function scan on a string/comment-stripped lowercase view so keywords
    // inside literals cannot false-match.
    let cleaned = strip_strings_and_comments(sql).to_lowercase();
    for function in DENIED_FUNCTIONS {
        let mut from = 0;
        while let Some(relative) = cleaned[from..].find(function) {
            let position = from + relative;
            let before_ok = match cleaned[..position].chars().next_back() {
                None => true,
                Some(ch) => !(ch.is_alphanumeric() || ch == '_'),
            };
            let after = cleaned[position + function.len()..].trim_start();
            if before_ok && after.starts_with('(') {
                return Err(DenylistError::new(format!(
                    "forbidden function: {function}()"
                )));
            }
            from = position + function.len();
        }
    }

    for statement in &statements {
        let (verb, body) = effective_statement(statement);
        if DENIED_LEADING_KEYWORDS.contains(&verb.as_str()) {
            return Err(DenylistError::new(format!("forbidden statement: {verb}")));
        }
        if MUTATING_KEYWORDS.contains(&verb.as_str()) {
            for table in referenced_tables_for_mutation(&body) {
                if is_protected_table(&table) {
                    return Err(DenylistError::new(format!(
                        "forbidden mutation on framework table: {table}"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Return SQL with string literals and comments replaced by single spaces.
///
/// Double-quoted `"col"` and bracket-quoted `[col]` identifiers stay intact so
/// the table extractor can still see them. Unterminated comments drop the
/// remainder, exactly as the Python scanner does.
pub fn strip_strings_and_comments(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let length = bytes.len();
    let mut out = Vec::with_capacity(length);
    let mut index = 0;
    while index < length {
        let byte = bytes[index];
        if byte == b'-' && index + 1 < length && bytes[index + 1] == b'-' {
            match find_byte(bytes, b'\n', index) {
                Some(newline) => {
                    out.push(b' ');
                    index = newline + 1;
                }
                None => break,
            }
            continue;
        }
        if byte == b'/' && index + 1 < length && bytes[index + 1] == b'*' {
            match find_sequence(bytes, b"*/", index + 2) {
                Some(close) => {
                    // One space, not nothing: a comment glued between tokens
                    // (`INSERT INTO/**/_tbl`) must not fuse them.
                    out.push(b' ');
                    index = close + 2;
                }
                None => break,
            }
            continue;
        }
        if byte == b'\'' {
            let mut cursor = index + 1;
            while cursor < length {
                if bytes[cursor] == b'\'' {
                    if cursor + 1 < length && bytes[cursor + 1] == b'\'' {
                        cursor += 2;
                        continue;
                    }
                    break;
                }
                cursor += 1;
            }
            out.push(b' ');
            index = cursor + 1;
            continue;
        }
        out.push(byte);
        index += 1;
    }
    // INFALLIBLE: `out` only copies byte ranges of a valid UTF-8 `&str`
    // (comments/quotes are ASCII), so it remains valid UTF-8.
    String::from_utf8(out).unwrap_or_default()
}

/// True when the statement has anything beyond comments/whitespace.
pub fn has_executable_content(statement: &str) -> bool {
    !strip_strings_and_comments(statement).trim().is_empty()
}

/// Split SQL on top-level `;` (outside strings and comments).
///
/// Returned slices are the original statement text (strings/comments
/// preserved); comment-only chunks are skipped.
pub fn split_statements(sql: &str) -> Vec<String> {
    let bytes = sql.as_bytes();
    let length = bytes.len();
    let mut statements = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    let mut index = 0;
    while index < length {
        let byte = bytes[index];
        if byte == b'-' && index + 1 < length && bytes[index + 1] == b'-' {
            match find_byte(bytes, b'\n', index) {
                Some(newline) => {
                    current.extend_from_slice(&bytes[index..=newline]);
                    index = newline + 1;
                }
                None => {
                    current.extend_from_slice(&bytes[index..]);
                    index = length;
                }
            }
            continue;
        }
        if byte == b'/' && index + 1 < length && bytes[index + 1] == b'*' {
            match find_sequence(bytes, b"*/", index + 2) {
                Some(close) => {
                    current.extend_from_slice(&bytes[index..close + 2]);
                    index = close + 2;
                }
                None => {
                    current.extend_from_slice(&bytes[index..]);
                    index = length;
                }
            }
            continue;
        }
        if byte == b'\'' {
            current.push(b'\'');
            let mut cursor = index + 1;
            while cursor < length {
                if bytes[cursor] == b'\'' {
                    if cursor + 1 < length && bytes[cursor + 1] == b'\'' {
                        current.extend_from_slice(b"''");
                        cursor += 2;
                        continue;
                    }
                    current.push(b'\'');
                    cursor += 1;
                    break;
                }
                current.push(bytes[cursor]);
                cursor += 1;
            }
            index = cursor;
            continue;
        }
        if byte == b';' {
            push_statement(&mut statements, &current);
            current.clear();
            index += 1;
            continue;
        }
        current.push(byte);
        index += 1;
    }
    push_statement(&mut statements, &current);
    statements
}

fn push_statement(statements: &mut Vec<String>, bytes: &[u8]) {
    // INFALLIBLE: `bytes` only contains byte ranges copied from a valid `&str`.
    let statement = String::from_utf8(bytes.to_vec()).unwrap_or_default();
    let statement = statement.trim();
    if !statement.is_empty() && has_executable_content(statement) {
        statements.push(statement.to_string());
    }
}

/// Resolve a statement to `(effective_verb, policy_body)`.
///
/// For `WITH`-prefixed statements SQLite allows `WITH ... INSERT/UPDATE/DELETE`,
/// so the verb is the first top-level main-clause keyword after the CTE list
/// and `policy_body` starts at that verb.
pub fn effective_statement(statement: &str) -> (String, String) {
    let cleaned = strip_strings_and_comments(statement);
    let words = top_level_words(&cleaned);
    let Some((first, first_position)) = words.first() else {
        return (String::new(), cleaned);
    };
    let verb = first.to_uppercase();
    if verb != "WITH" {
        return (verb, cleaned[*first_position..].to_string());
    }
    for (word, position) in &words[1..] {
        let upper = word.to_uppercase();
        if WITH_MAIN_VERBS.contains(&upper.as_str()) {
            return (upper, cleaned[*position..].to_string());
        }
    }
    (verb, cleaned)
}

/// `(word, byte_offset)` pairs for word tokens at paren depth 0.
pub fn top_level_words(cleaned: &str) -> Vec<(String, usize)> {
    let mut words: Vec<(String, usize)> = Vec::new();
    let mut depth = 0usize;
    let mut start: Option<usize> = None;
    let flush = |words: &mut Vec<(String, usize)>, start: &mut Option<usize>, end: usize| {
        if let Some(begin) = start.take() {
            words.push((cleaned[begin..end].to_string(), begin));
        }
    };
    for (index, ch) in cleaned.char_indices() {
        if ch == '(' {
            flush(&mut words, &mut start, index);
            depth += 1;
        } else if ch == ')' {
            start = None;
            depth = depth.saturating_sub(1);
        } else if depth == 0 && (ch.is_alphanumeric() || ch == '_') {
            if start.is_none() {
                start = Some(index);
            }
        } else {
            flush(&mut words, &mut start, index);
        }
    }
    flush(&mut words, &mut start, cleaned.len());
    words
}

/// Strip identifier quoting/punctuation so names can be compared.
pub fn strip_identifier(name: &str) -> String {
    name.trim_matches(|ch| IDENTIFIER_TRIM.contains(&ch))
        .to_string()
}

/// Best-effort table names targeted by a mutating statement.
///
/// Conservative: when extraction cannot tell, nothing is returned and the SQL
/// is allowed through. `_*` writes are still independently refused by
/// `tracker_upsert`.
pub fn referenced_tables_for_mutation(statement: &str) -> Vec<String> {
    let tokens: Vec<&str> = statement.split_whitespace().collect();
    if tokens.is_empty() {
        return Vec::new();
    }
    let head = tokens[0].to_uppercase();
    let rest = &tokens[1..];
    let rest_upper: Vec<String> = rest.iter().map(|token| token.to_uppercase()).collect();

    match head.as_str() {
        "INSERT" | "REPLACE" => find_after(&rest_upper, rest, "INTO"),
        "DELETE" => find_after(&rest_upper, rest, "FROM"),
        "UPDATE" => {
            let mut index = 0;
            if rest_upper
                .first()
                .is_some_and(|token| token.as_str() == "OR")
                && rest_upper.len() >= 2
            {
                index = 2;
            }
            rest.get(index)
                .map(|name| vec![strip_identifier(name)])
                .unwrap_or_default()
        }
        "TRUNCATE" => {
            let mut index = 0;
            if rest_upper
                .first()
                .is_some_and(|token| token.as_str() == "TABLE")
            {
                index = 1;
            }
            rest.get(index)
                .map(|name| vec![strip_identifier(name)])
                .unwrap_or_default()
        }
        "CREATE" | "DROP" | "ALTER" => {
            let mut index = 0;
            while rest_upper.get(index).is_some_and(|token| {
                matches!(token.as_str(), "TEMP" | "TEMPORARY" | "UNIQUE" | "VIRTUAL")
            }) {
                index += 1;
            }
            let Some(kind) = rest_upper.get(index).map(String::as_str) else {
                return Vec::new();
            };
            if !matches!(kind, "TABLE" | "INDEX" | "VIEW" | "TRIGGER") {
                return Vec::new();
            }
            index += 1;
            if slice_eq(&rest_upper, index, &["IF", "NOT", "EXISTS"]) {
                index += 3;
            } else if slice_eq(&rest_upper, index, &["IF", "EXISTS"]) {
                index += 2;
            }
            let mut names = Vec::new();
            if let Some(name) = rest.get(index) {
                names.push(strip_identifier(name));
            }
            if kind == "INDEX" || kind == "TRIGGER" {
                for (position, token) in rest_upper.iter().enumerate().skip(index + 1) {
                    if token == "ON" {
                        if let Some(name) = rest.get(position + 1) {
                            names.push(strip_identifier(name));
                        }
                        break;
                    }
                }
            }
            names.retain(|name| !name.is_empty());
            names
        }
        _ => Vec::new(),
    }
}

fn find_after(upper: &[String], original: &[&str], keyword: &str) -> Vec<String> {
    for (index, token) in upper.iter().enumerate() {
        if token == keyword
            && let Some(name) = original.get(index + 1)
        {
            return vec![strip_identifier(name)];
        }
    }
    Vec::new()
}
fn slice_eq(values: &[String], start: usize, wanted: &[&str]) -> bool {
    if start + wanted.len() > values.len() {
        return false;
    }
    wanted
        .iter()
        .enumerate()
        .all(|(offset, want)| values[start + offset].as_str() == *want)
}

fn find_byte(bytes: &[u8], needle: u8, from: usize) -> Option<usize> {
    bytes
        .iter()
        .enumerate()
        .skip(from)
        .find_map(|(index, byte)| (*byte == needle).then_some(index))
}

fn find_sequence(bytes: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from >= bytes.len() {
        return None;
    }
    bytes[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|relative| from + relative)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn denied(sql: &str, fragment: &str) {
        match validate_sql(sql) {
            Ok(()) => panic!("should be denied: {sql}"),
            Err(error) => assert!(
                error.message.contains(fragment),
                "{sql:?} => {:?}, want {fragment:?}",
                error.message
            ),
        }
    }

    fn allowed(sql: &str) {
        if let Err(error) = validate_sql(sql) {
            panic!("should be allowed: {sql:?}: {}", error.message);
        }
    }

    // Parity: core/tests/test_tracker_db.py::test_validate_sql_allows
    #[test]
    fn allows_queen_ddl_dml_and_protected_selects() {
        for sql in [
            "CREATE TABLE t (id INTEGER)",
            "CREATE TABLE IF NOT EXISTS t (id INTEGER)",
            "ALTER TABLE t ADD COLUMN name TEXT",
            "DROP TABLE t",
            "DROP TABLE IF EXISTS t",
            "CREATE INDEX idx ON t(id)",
            "CREATE UNIQUE INDEX uidx ON t(id)",
            "CREATE VIEW v AS SELECT 1",
            "INSERT INTO t VALUES (1)",
            "INSERT OR REPLACE INTO t VALUES (1)",
            "UPDATE t SET id = 1",
            "DELETE FROM t WHERE id = 1",
            "SELECT * FROM t",
            "SELECT * FROM _tracker_registry",
            "WITH x AS (SELECT 1) SELECT * FROM x",
            "WITH x AS (SELECT 1) DELETE FROM t WHERE id IN (SELECT * FROM x)",
            "BEGIN; INSERT INTO t VALUES (1); COMMIT",
            "SELECT 'ATTACH database x' AS note",
            "SELECT 1 -- PRAGMA foo",
            "SELECT 1 /* VACUUM */",
            "INSERT INTO t VALUES ('load_extension(x)')",
            "SELECT my_load_extension(1)",
            "INSERT INTO t VALUES ('a;b;c')",
        ] {
            allowed(sql);
        }
    }

    // Parity: core/tests/test_tracker_db.py::test_validate_sql_rejects_leading_keywords
    #[test]
    fn rejects_denied_leading_keywords_even_after_comments() {
        for sql in [
            "ATTACH DATABASE 'x' AS y",
            "DETACH DATABASE y",
            "PRAGMA table_info(t)",
            "PRAGMA user_version",
            "VACUUM",
            "REINDEX",
            "-- comment\nPRAGMA user_version",
            "/* hi */ VACUUM",
        ] {
            denied(sql, "forbidden statement");
        }
    }

    // Parity: core/tests/test_tracker_db.py::test_validate_sql_rejects_load_extension*
    #[test]
    fn rejects_load_extension_calls_but_not_strings_or_substrings() {
        for sql in [
            "SELECT load_extension('x')",
            "SELECT load_extension ('x')",
            "SELECT LOAD_EXTENSION('x')",
            "INSERT INTO t SELECT load_extension('x')",
        ] {
            denied(sql, "load_extension");
        }
        allowed("SELECT 'load_extension(' AS s");
        allowed("SELECT my_load_extension(1)");
    }

    // Parity: core/tests/test_tracker_db.py::test_validate_sql_rejects_protected_namespace
    #[test]
    fn rejects_protected_namespace_mutations() {
        for sql in [
            "DROP TABLE _tracker_meta",
            "DROP TABLE IF EXISTS _tracker_changes",
            "CREATE TABLE _hidden (id INTEGER)",
            "ALTER TABLE _tracker_meta ADD COLUMN x TEXT",
            "INSERT INTO _tracker_registry VALUES (1)",
            "UPDATE _tracker_meta SET value = 'x'",
            "DELETE FROM _tracker_changes",
            "INSERT INTO [_tracker_registry] VALUES (1)",
            "INSERT INTO `_tracker_registry` VALUES (1)",
            "CREATE INDEX ix ON _tracker_changes (id)",
            "WITH x AS (SELECT 1) DELETE FROM _tracker_meta",
            "WITH x AS (SELECT 1) INSERT INTO _tracker_meta VALUES (1)",
            "WITH x AS (SELECT 1) UPDATE _tracker_meta SET value = '1'",
            "INSERT INTO/**/_tracker_registry VALUES (1)",
            "/* hi */ DROP TABLE _tracker_registry",
            "DROP TRIGGER _tracker_chg__leads__ins",
            "DROP TRIGGER \"_tracker_chg__leads__upd\"",
        ] {
            denied(sql, "framework table");
        }
    }

    // Parity: core/tests/test_tracker_db.py::test_validate_sql_rejects_empty/_too_many_statements
    #[test]
    fn rejects_empty_comment_only_and_oversized_scripts() {
        denied("", "empty");
        denied("   ", "empty");
        denied("-- only a comment\n", "no executable");
        let oversized = "SELECT 1;".repeat(MAX_STATEMENTS_PER_CALL + 1);
        denied(&oversized, "too many statements");
    }

    // Parity: core/tests/test_tracker_db.py::test_validate_sql_rejects_one_bad_in_script
    #[test]
    fn rejects_a_script_atomically() {
        denied(
            "CREATE TABLE ok (id INTEGER); ATTACH DATABASE 'x' AS y",
            "forbidden statement: ATTACH",
        );
    }

    // Parity: framework/host/tracker_db.py::_effective_statement
    #[test]
    fn effective_verb_resolves_with_prefixed_dml() {
        assert_eq!(
            effective_statement("WITH x AS (SELECT 1) DELETE FROM t").0,
            "DELETE"
        );
        assert_eq!(effective_statement("/* hi */ PRAGMA x").0, "PRAGMA");
        assert_eq!(effective_statement("INSERT INTO t VALUES (1)").0, "INSERT");
        assert_eq!(effective_statement("  ").0, "");
    }

    // Parity: framework/host/tracker_db.py::_split_statements
    #[test]
    fn splitter_keeps_semicolons_inside_strings() {
        let statements = split_statements("INSERT INTO t VALUES (';'); SELECT 1");
        assert_eq!(statements.len(), 2);
        assert_eq!(statements[1], "SELECT 1");
    }

    // Parity: framework/host/tracker_db.py::_referenced_tables_for_mutation
    #[test]
    fn table_extraction_handles_quoting_and_targets() {
        assert_eq!(
            referenced_tables_for_mutation("INSERT INTO [t] VALUES (1)"),
            vec!["t".to_string()]
        );
        assert_eq!(
            referenced_tables_for_mutation("CREATE UNIQUE INDEX IF NOT EXISTS i ON t (x)"),
            vec!["i".to_string(), "t".to_string()]
        );
        assert_eq!(
            referenced_tables_for_mutation("UPDATE OR REPLACE t SET x = 1"),
            vec!["t".to_string()]
        );
        assert!(referenced_tables_for_mutation("SELECT 1").is_empty());
    }
}
