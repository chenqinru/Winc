pub mod runner;
pub mod xml;

use std::path::{Path, PathBuf};

pub fn target(path: &Path) -> String {
    peg(&path.to_string_lossy())
}

/// An empty peg revision allows filenames with an embedded @.
pub fn peg(target: &str) -> String {
    if target.contains('@') || target.contains("%40") {
        format!("{target}@")
    } else {
        target.to_owned()
    }
}

#[allow(
    clippy::disallowed_methods,
    reason = "standalone plugin normalizes Windows verbatim paths below"
)]
pub fn normalize(path: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        let text = resolved.to_string_lossy();
        if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{share}"));
        }
        if let Some(drive) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(drive);
        }
    }
    resolved
}

/// Resolve aliases to the containing directory without following a versioned symlink.
pub fn normalize_parent(path: PathBuf) -> PathBuf {
    if let Some((parent, name)) = path.parent().zip(path.file_name()) {
        normalize(parent).join(name)
    } else {
        path
    }
}

/// Join decoded SVN paths to a URL without changing its already escaped prefix.
pub fn url_path(base: &str, path: &str) -> String {
    use std::fmt::Write as _;
    let mut url = base.trim_end_matches('/').to_owned();
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                url.push(char::from(byte))
            }
            _ => {
                let _ = write!(url, "%{byte:02X}");
            }
        }
    }
    url
}

pub fn relative_url<'a>(root: &str, url: &'a str) -> Option<&'a str> {
    let root = root.trim_end_matches('/');
    if root == url.trim_end_matches('/') {
        Some("")
    } else {
        url.strip_prefix(root)?.strip_prefix('/')
    }
}

pub fn decode_url(path: &str) -> String {
    let mut output = Vec::with_capacity(path.len());
    let mut bytes = path.bytes().peekable();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let mut digits = bytes.clone();
            let hex = digits
                .next()
                .and_then(|ch| char::from(ch).to_digit(16))
                .zip(digits.next().and_then(|ch| char::from(ch).to_digit(16)));
            if let Some((high, low)) = hex {
                output.push((high * 16 + low) as u8);
                bytes = digits;
                continue;
            }
        }
        output.push(byte);
    }
    String::from_utf8_lossy(&output).into_owned()
}
