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

/// Parse `.env` contents. An error has the line number and variable name
/// when they can be found, and never the line's text.
pub(crate) fn parse(contents: &str) -> Result<Vec<(String, String)>, ParseError> {
    // dotenvy skips a byte order mark only when it loads a file itself
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    dotenvy::from_read_iter(contents.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| match e {
            dotenvy::Error::LineParse(text, _) => invalid_line(contents, &text),
            dotenvy::Error::Io(e) => (None, None, format!("the file can't be read: {e}")),
            // `EnvVar` carries no value; anything newer is described
            // without its payload, which may hold the line
            _ => (None, None, "the file is invalid".to_string()),
        })
}

fn invalid_line(contents: &str, text: &str) -> ParseError {
    let message = "the line is invalid".to_string();
    let Some(at) = contents.find(text) else {
        return (None, None, "a line is invalid".to_string());
    };
    let start = contents[..at].rfind('\n').map_or(0, |nl| nl + 1);
    let number = contents[..start].matches('\n').count() + 1;
    let line = contents[start..]
        .lines()
        .next()
        .unwrap_or_default()
        .trim_start();
    // the name, if the part up to `=` is a valid assignment on its own
    let name = line.find('=').and_then(|eq| {
        dotenvy::from_read_iter(&line.as_bytes()[..=eq])
            .next()?
            .ok()
            .map(|(name, _)| name)
    });
    (Some(number), name, message)
}
