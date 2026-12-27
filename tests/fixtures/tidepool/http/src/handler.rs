//! Tidepool WAGI application fixture.
//!
//! The response bodies are the canonical files under `tests/fixtures/tidepool/`.
//! The path and query response headers expose the existing CGI metadata so the
//! installed qualification can assert `PATH_INFO` and separate `QUERY_STRING`.

use wagi_guest as wagi;

struct Tidepool;

impl wagi::AsyncGuest for Tidepool {
    async fn run() -> Result<(), ()> {
        let path = wagi::path();
        let query = wagi::query();
        let (status, body): (u16, &'static [u8]) = match path.as_str() {
            "/" => (200, include_bytes!("../../index.html")),
            "/about" => (200, include_bytes!("../../about.html")),
            "/docs" => (200, include_bytes!("../../docs.html")),
            "/contact" => (200, include_bytes!("../../contact.html")),
            _ => (404, include_bytes!("../../missing.html")),
        };
        let headers = [
            ("Content-Type", "text/html; charset=utf-8"),
            ("X-Tidepool-Path", path.as_str()),
            ("X-Tidepool-Query", query.as_str()),
        ];
        wagi::respond_bytes_async(status, &headers, body)
            .await
            .map_err(|error| eprintln!("Tidepool response failed: {error}"))
    }
}

wagi::export_async!(Tidepool);
