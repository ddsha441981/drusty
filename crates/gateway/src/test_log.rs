//! Shared JSON log capture for gateway unit tests (one global subscriber per
//! test binary; avoids per-thread subscriber races between test modules).

use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};

static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();

/// Captures every tracing event written after installation.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

/// Installs one global JSON subscriber for the test binary and returns the
/// shared log buffer.
pub fn capture_logs() -> &'static Arc<Mutex<Vec<u8>>> {
    LOGS.get_or_init(|| {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let writer = Capture(buf.clone());
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .finish();
        let _ = tracing::subscriber::set_global_default(subscriber);
        buf
    })
}

/// Returns everything captured so far as UTF-8 text.
pub fn captured_text() -> String {
    let Some(buf) = LOGS.get() else {
        return String::new();
    };
    match buf.lock() {
        Ok(inner) => String::from_utf8_lossy(&inner).into_owned(),
        Err(_) => String::new(),
    }
}

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut inner) = self.0.lock() {
            inner.extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
