//! Reading `.env` files with `dotenvy` (the `dotenv` feature).

use std::io;
use std::path::Path;

use crate::config::DotEnvError;

/// Read the `.env` file at `path`: `Ok(None)` when it doesn't exist. The
/// assignments come back in file order.
pub(crate) fn read(path: &Path) -> Result<Option<Vec<(String, String)>>, DotEnvError> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(DotEnvError::new(
                path,
                None,
                None,
                format!("the file can't be read: {e}"),
            ))
        }
    };
    parse(&contents)
        .map(Some)
        .map_err(|(line, variable, message)| DotEnvError::new(path, line, variable, message))
}

type ParseError = (Option<usize>, Option<String>, String);

/// Files longer than this get no line number in a syntax error (finding it
/// re-parses each prefix of the file).
const MAX_LOCATED_LINES: usize = 10_000;

/// Parse `.env` contents. An error has the line number, and the variable
/// when it is certain, and never the line's text.
pub(crate) fn parse(contents: &str) -> Result<Vec<(String, String)>, ParseError> {
    // dotenvy skips a byte order mark only when it loads a file itself
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    dotenvy::from_read_iter(contents.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| match e {
            dotenvy::Error::LineParse(text, index) => invalid_line(contents, &text, index),
            dotenvy::Error::Io(e) => (None, None, format!("the file can't be read: {e}")),
            // `EnvVar` carries no value; anything newer is described
            // without its payload, which may hold the line
            _ => (None, None, "the file is invalid".to_string()),
        })
}

/// The first error dotenvy reports for `contents`, if it is a syntax error.
fn first_line_error(contents: &str) -> Option<String> {
    match dotenvy::from_read_iter(contents.as_bytes()).find_map(Result::err)? {
        dotenvy::Error::LineParse(text, _) => Some(text),
        _ => None,
    }
}

/// Locate the item dotenvy failed on. `text` is what it failed on: the
/// whole item (one logical line, which a quoted value can spread over
/// several lines) for an error in the name, or just the value for an error
/// in the value. Searching the file for it could match inside an earlier
/// multi-line value, so instead parse growing prefixes of the file: dotenvy
/// reads line by line, so the shortest prefix that fails with exactly
/// `text` ends on its last line, and it starts that many lines up.
fn invalid_line(contents: &str, text: &str, index: usize) -> ParseError {
    let mut ends = contents
        .match_indices('\n')
        .map(|(i, _)| i + 1)
        .collect::<Vec<_>>();
    if ends.last() != Some(&contents.len()) {
        ends.push(contents.len());
    }
    let last = if ends.len() > MAX_LOCATED_LINES {
        None
    } else {
        ends.iter()
            .position(|&end| first_line_error(&contents[..end]).as_deref() == Some(text))
    };
    let Some(last) = last else {
        return (None, None, "a line is invalid".to_string());
    };
    let spread = text
        .strip_suffix('\n')
        .unwrap_or(text)
        .matches('\n')
        .count();
    let first = last.saturating_sub(spread);
    let line = contents.lines().nth(first).unwrap_or_default();
    (
        Some(first + 1),
        certain_name(line, text, index),
        "the line is invalid".to_string(),
    )
}

/// The variable a failing item assigns, only when it is certain. `line` is
/// the item's first line in the file. Either dotenvy failed in the value
/// (`text` is the value, and the line is `NAME=` then that value), or it
/// failed on the whole item after its `=`. The name must also be
/// conventional (`[A-Z_][A-Z0-9_]*`, after an optional `export`). A line
/// that fails in its name, or doesn't look like an assignment (a stray
/// piece of a secret), gets no name.
fn certain_name(line: &str, text: &str, index: usize) -> Option<String> {
    let line = line.trim_end();
    let text_first = text.lines().next().unwrap_or_default().trim_end();
    let head = if line == text_first || line.trim_start() == text_first {
        // the whole item: it must have failed after its `=`
        let eq = line.find('=')?;
        // `index` counts from the start of the item, like `eq`
        if index <= eq {
            return None;
        }
        &line[..eq]
    } else {
        // just the value: the line is `NAME=` + whitespace + the value
        let head = line.strip_suffix(text_first)?.trim_end();
        head.strip_suffix('=')?
    };
    let head = head.trim();
    let name = head.strip_prefix("export ").map_or(head, str::trim);
    let conventional = name.starts_with(|c: char| c.is_ascii_uppercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    conventional.then(|| name.to_string())
}
