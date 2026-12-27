//! LSP's framing: headers, an empty line and a message of JSON.

use std::io::{self, BufRead, Read, Write};

use serde_json::Value;

/// The largest message that is read.
const LIMIT: u64 = 64 * 1024 * 1024;
/// The most that the headers of one message take.
const HEADERS: u64 = 8 * 1024;

/// The next message of `input`, or `None` at its end, also within a message.
/// After an error there is no telling where the next one starts.
pub fn read(input: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut headers = Read::by_ref(input).take(HEADERS);
    let mut length = None;
    loop {
        let mut line = Vec::new();
        headers.read_until(b'\n', &mut line)?;
        if !line.ends_with(b"\n") {
            if headers.limit() == 0 {
                return Err(broken("the headers of a message do not end".to_owned()));
            }
            return Ok(None);
        }
        let line = String::from_utf8_lossy(line.trim_ascii());
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            let value = value.trim();
            let number = value.parse::<u64>();
            length = Some(number.map_err(|_| broken(format!("Content-Length is `{value}`")))?);
        }
    }
    let Some(length) = length else {
        return Err(broken("a message has no Content-Length".to_owned()));
    };
    if length > LIMIT {
        return Err(broken(format!(
            "a message of {length} bytes is more than the {LIMIT} that are read"
        )));
    }
    let mut message = Vec::new();
    Read::by_ref(input).take(length).read_to_end(&mut message)?;
    Ok((message.len() as u64 == length).then_some(message))
}

fn broken(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

pub fn write(output: &mut impl Write, message: &Value) -> io::Result<()> {
    let message = message.to_string();
    let framed = format!("Content-Length: {}\r\n\r\n{message}", message.len());
    output.write_all(framed.as_bytes())?;
    output.flush()
}
