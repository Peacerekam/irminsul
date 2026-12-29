//! Keeps wish history keys out of the log, whichever crate logs them.

use std::io::{self, Write};
use std::sync::LazyLock;

use regex::bytes::Regex;

/// The `authkey` parameter of a wish history link, also when the link is
/// itself URL encoded.  Leaves `authkey_ver` and the like alone.
static AUTHKEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)(authkey(?:=|%3D))[^&\s"'<>]+"#).unwrap());

/// [`Write`] adapter that hides `authkey` values.  Each write must hold whole
/// log lines, as tracing's do, since a key split over two would be missed.
pub struct RedactKeys<W>(pub W);

impl<W: Write> Write for RedactKeys<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .write_all(&AUTHKEY.replace_all(buf, &b"${1}[hidden]"[..]))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redact(text: &str) -> String {
        let mut out = Vec::new();
        RedactKeys(&mut out).write_all(text.as_bytes()).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn hides_only_the_key() {
        assert_eq!(
            redact("GET \"https://a.invalid/?authkey_ver=1&authkey=s%2fecret%3d&lang=en\" ok\n"),
            "GET \"https://a.invalid/?authkey_ver=1&authkey=[hidden]&lang=en\" ok\n"
        );
        assert_eq!(
            redact("authkey=one\nauthkey=two"),
            "authkey=[hidden]\nauthkey=[hidden]"
        );
        assert_eq!(redact("u=x%3Fauthkey%3Dsecret"), "u=x%3Fauthkey%3D[hidden]");
        assert_eq!(redact("nothing to hide\n"), "nothing to hide\n");
    }

    /// Through tracing and its non-blocking writer, as `main.rs` sets it up.
    #[test]
    fn hides_the_key_in_logged_events() {
        let path = tempfile::NamedTempFile::new().unwrap().into_temp_path();
        let file = std::fs::File::create(&path).unwrap();
        let (writer, guard) = tracing_appender::non_blocking(RedactKeys(file));
        let subscriber = tracing_subscriber::fmt().with_writer(writer).finish();
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(url = "https://a.invalid/?authkey=secret&b=1", "found it");
        });
        drop(guard);

        let log = std::fs::read_to_string(&path).unwrap();
        assert!(
            log.contains("found it") && log.contains("authkey=[hidden]&b=1"),
            "{log}"
        );
        assert!(!log.contains("secret"), "{log}");
    }
}
