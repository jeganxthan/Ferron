//! The system clipboard, through `wl-copy` and `wl-paste`, so that images and
//! files can come from and go to other apps.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const FILES: &str = "text/uri-list";

pub enum Content {
    Files(Vec<PathBuf>),
    /// An image that is not a file, such as a screenshot, as this MIME type.
    Image(String),
    Nothing,
}

/// What the clipboard holds. `Err` if `wl-paste` cannot be run.
pub fn read() -> io::Result<Content> {
    // It fails when the clipboard is empty, and then lists nothing.
    let types = Command::new("wl-paste").arg("--list-types").output()?;
    let types = String::from_utf8_lossy(&types.stdout).into_owned();
    if types.lines().any(|t| t == FILES) {
        let list = Command::new("wl-paste")
            .args(["--no-newline", "--type", FILES])
            .output()?;
        let paths = parse(&list.stdout);
        if !paths.is_empty() {
            return Ok(Content::Files(paths));
        }
    }
    Ok(image_type(&types).map_or(Content::Nothing, |t| Content::Image(t.to_owned())))
}

fn image_type(types: &str) -> Option<&str> {
    let mut images = types.lines().filter(|t| extension(t).is_some());
    let first = images.next()?;
    // PNG loses nothing, so take it when there is a choice.
    Some(if types.lines().any(|t| t == "image/png") {
        "image/png"
    } else {
        first
    })
}

fn extension(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/bmp" => "bmp",
        "image/tiff" => "tiff",
        "image/svg+xml" => "svg",
        _ => return None,
    })
}

/// Writes the clipboard's image to a new file in `dir`, never over another.
pub fn save_image(dir: &Path, mime: &str) -> io::Result<PathBuf> {
    let extension = extension(mime).ok_or_else(|| io::Error::other("Unknown image type"))?;
    let (path, file) = create(dir, extension)?;
    // The image goes straight to the file, not through this process.
    let status = Command::new("wl-paste")
        .args(["--type", mime])
        .stdout(file)
        .status();
    let empty = fs::metadata(&path).map_or(true, |m| m.len() == 0);
    match status {
        Ok(status) if status.success() && !empty => Ok(path),
        result => {
            let _ = fs::remove_file(&path);
            result?;
            Err(io::Error::other(
                "The image could not be read from the clipboard",
            ))
        }
    }
}

fn create(dir: &Path, extension: &str) -> io::Result<(PathBuf, File)> {
    for n in 1.. {
        let name = match n {
            1 => format!("Pasted image.{extension}"),
            n => format!("Pasted image ({n}).{extension}"),
        };
        let path = dir.join(name);
        match File::create_new(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

/// Offers `paths` to other apps. `wl-copy` stays behind to serve them.
pub fn write(paths: &[PathBuf]) -> io::Result<()> {
    let mut child = Command::new("wl-copy")
        .args(["--type", FILES])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(list(paths).as_bytes())?;
    }
    child.wait().map(drop)
}

pub fn clear() {
    let _ = Command::new("wl-copy").arg("--clear").status();
}

pub fn list(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for path in paths {
        out.push_str("file://");
        for &byte in path.as_os_str().as_bytes() {
            if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
                out.push(char::from(byte));
            } else {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
        out.push_str("\r\n");
    }
    out
}

/// The local files in a URI list.
pub fn parse(list: &[u8]) -> Vec<PathBuf> {
    let lines = list.split(|&b| b == b'\n').map(<[u8]>::trim_ascii);
    lines
        .filter_map(|line| {
            let rest = line.strip_prefix(b"file://")?;
            let path = rest.strip_prefix(b"localhost").unwrap_or(rest);
            path.starts_with(b"/").then(|| PathBuf::from(decode(path)))
        })
        .collect()
}

pub fn decode(bytes: &[u8]) -> OsString {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = (bytes[i] == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        out.push(escaped.unwrap_or(bytes[i]));
        i += if escaped.is_some() { 3 } else { 1 };
    }
    OsString::from_vec(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_lists_survive_a_round_trip() {
        let paths = vec![
            PathBuf::from("/a b/50% #1.txt"),
            PathBuf::from(OsString::from_vec(b"/caf\xc3\xa9/\xff".to_vec())),
        ];
        assert_eq!(parse(list(&paths).as_bytes()), paths);
        assert_eq!(
            parse(b"# note\r\nhttps://x/y\r\nfile://localhost/etc\n"),
            [PathBuf::from("/etc")]
        );
        assert_eq!(parse(b"file:///100%"), [PathBuf::from("/100%")]);
    }

    #[test]
    fn png_is_preferred_and_other_types_are_not_images() {
        assert_eq!(
            image_type("text/html\nimage/jpeg\nimage/png"),
            Some("image/png")
        );
        assert_eq!(image_type("image/jpeg\nSAVE_TARGETS"), Some("image/jpeg"));
        assert_eq!(image_type("text/plain"), None);
    }
}
