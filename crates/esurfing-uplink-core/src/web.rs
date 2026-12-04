//! The control panel assets, compiled into the binary the way Go's `//go:embed`
//! does it. The files stay in the repository's `web/` directory, so the sources
//! remain browsable and hand-editable; `build.rs` deflates them on the way in
//! and the daemon serves those bytes with `Content-Encoding: gzip`.

/// One asset as served: what it is, how it is encoded, and the bytes.
pub struct Asset {
    pub content_type: &'static str,
    pub encoding: &'static str,
    pub body: &'static [u8],
}

const INDEX_HTML: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/index.html.gz"));
const APP_CSS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/app.css.gz"));
const APP_JS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/app.js.gz"));

const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JS: &str = "application/javascript; charset=utf-8";
const GZIP: &str = "gzip";

/// Content type, encoding and bytes for one of the three assets, by path.
pub fn asset(path: &str) -> Option<Asset> {
    let (content_type, body) = match path {
        "/" | "/index.html" => (HTML, INDEX_HTML),
        "/app.css" => (CSS, APP_CSS),
        "/app.js" => (JS, APP_JS),
        _ => return None,
    };
    Some(Asset {
        content_type,
        encoding: GZIP,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_path_serves_a_gzip_stream() {
        for path in ["/", "/index.html", "/app.css", "/app.js"] {
            let asset = asset(path).expect("asset");
            assert_eq!(asset.encoding, "gzip");
            assert_eq!(
                &asset.body[..2],
                &[0x1f, 0x8b],
                "{path} is not a gzip stream"
            );
        }
    }

    #[test]
    fn the_panel_is_smaller_than_its_sources() {
        let total: usize = ["/", "/app.css", "/app.js"]
            .iter()
            .map(|p| asset(p).expect("asset").body.len())
            .sum();
        assert!(total < 60_000, "compressed panel is {total} bytes");
    }

    #[test]
    fn unknown_paths_are_not_assets() {
        assert!(asset("/api/state").is_none());
        assert!(asset("/../Cargo.toml").is_none());
    }
}
