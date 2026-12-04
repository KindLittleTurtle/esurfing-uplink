//! Compresses the control panel assets while the crate builds.
//!
//! The three files in the repository's `web/` directory are the single source
//! both implementations serve. They are deflated here rather than at run time,
//! so the binary carries about 30 KB of panel instead of 115 KB, every browser
//! unpacks it without help, and the daemon needs no decompressor of its own.
//! The bytes go into `OUT_DIR` and `web.rs` includes them with `include_bytes!`.

use std::io::Write;
use std::path::PathBuf;
use std::process::exit;

fn main() {
    let here = match std::env::var("CARGO_MANIFEST_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(e) => {
            eprintln!("build script: CARGO_MANIFEST_DIR is unset: {e}");
            exit(1);
        }
    };
    let out = match std::env::var("OUT_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(e) => {
            eprintln!("build script: OUT_DIR is unset: {e}");
            exit(1);
        }
    };

    for name in ["index.html", "app.css", "app.js"] {
        let source = here.join("../../web").join(name);
        println!("cargo:rerun-if-changed={}", source.display());

        let data = match std::fs::read(&source) {
            Ok(data) => data,
            Err(e) => {
                eprintln!("build script: cannot read {}: {e}", source.display());
                exit(1);
            }
        };

        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        if let Err(e) = encoder.write_all(&data) {
            eprintln!("build script: cannot compress {name}: {e}");
            exit(1);
        }
        let packed = match encoder.finish() {
            Ok(packed) => packed,
            Err(e) => {
                eprintln!("build script: cannot compress {name}: {e}");
                exit(1);
            }
        };

        let target = out.join(format!("{name}.gz"));
        if let Err(e) = std::fs::write(&target, &packed) {
            eprintln!("build script: cannot write {}: {e}", target.display());
            exit(1);
        }
    }
}
