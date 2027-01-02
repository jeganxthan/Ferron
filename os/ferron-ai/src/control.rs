//! Talks to Ferron Browser over its control socket: one JSON object per line, one line back.
use crate::Result;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    time::{Duration, Instant},
};

const ANSWER_LIMIT: u64 = 64 * 1024;

pub(crate) fn connect() -> Option<UnixStream> {
    let folder = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    UnixStream::connect(folder.join("ferron-browser/control.sock")).ok()
}

/// Waits for a browser that is starting.
pub(crate) fn wait() -> Option<UnixStream> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(8) {
        if let Some(stream) = connect() {
            return Some(stream);
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    None
}

pub(crate) fn open(mut stream: UnixStream, url: &str) -> Result<()> {
    let silent = |_| "Ferron Browser didn't answer.".to_string();
    let limit = Some(Duration::from_secs(12));
    stream.set_read_timeout(limit).and_then(|_| stream.set_write_timeout(limit)).map_err(silent)?;
    writeln!(stream, "{}", json!({"do": "open", "url": url})).map_err(silent)?;
    let mut line = String::new();
    BufReader::new(stream.take(ANSWER_LIMIT)).read_line(&mut line).map_err(silent)?;
    match serde_json::from_str::<Value>(&line) {
        Ok(answer) if answer["ok"] == true => Ok(()),
        Ok(answer) => Err(format!("Ferron Browser: {}", answer["error"].as_str().unwrap_or("the page could not be opened."))),
        Err(_) => Err("Ferron Browser didn't answer.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sends_one_line_and_reads_the_answer() {
        for (answer, good) in [("{\"ok\":true}\n", true), ("{\"ok\":false,\"error\":\"No.\"}\n", false), ("", false)] {
            let (ours, theirs) = UnixStream::pair().unwrap();
            let browser = std::thread::spawn(move || {
                let mut line = String::new();
                BufReader::new(&theirs).read_line(&mut line).unwrap();
                (&theirs).write_all(answer.as_bytes()).unwrap();
                line
            });
            assert_eq!(open(ours, "https://example.com/?q=a\nb").is_ok(), good);
            let request: Value = serde_json::from_str(&browser.join().unwrap()).unwrap();
            assert_eq!(request, json!({"do": "open", "url": "https://example.com/?q=a\nb"}));
        }
    }
}
