// Standalone example adapter. Compile directly with rustc; no CodeForge crates.
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::time::Duration;

fn main() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("hold-stdout")) {
        std::fs::write("adapter-descendant", "started").unwrap();
        std::thread::sleep(Duration::from_secs(5));
        return;
    }
    let path = PathBuf::from(std::env::args_os().next().unwrap());
    let mode = path.file_stem().unwrap().to_str().unwrap();
    assert_eq!(std::env::args_os().count(), 1);
    assert!(std::env::var_os("CODEFORGE_FIXTURE_SECRET").is_none());
    std::fs::write("adapter-started", mode).unwrap();

    let mut request = String::new();
    io::stdin().take(4097).read_to_string(&mut request).unwrap();
    assert_eq!(
        request,
        "{\"type\":\"hello\",\"adapter_id\":\"fixture\",\"supported_versions\":[1]}\n"
    );
    eprintln!("fixture logs are not handshake data");
    match mode {
        "overflow" => {
            io::stdout().write_all(&[b'x'; 8192]).unwrap();
            return;
        }
        "stall" => {
            std::thread::sleep(Duration::from_secs(3));
            std::fs::write("adapter-late", "the child was not stopped").unwrap();
        }
        _ => {}
    }
    let id = if mode == "wrong_id" {
        "different"
    } else {
        "fixture"
    };
    let version = if mode == "wrong_version" { 2 } else { 1 };
    let capabilities = if mode == "wrong_capability" {
        "[]"
    } else {
        r#"["diagnostics"]"#
    };
    println!(
        r#"{{"type":"hello_ack","adapter_id":"{id}","version":{version},"capabilities":{capabilities}}}"#
    );
    if mode == "held_stdout" {
        // The grandchild temporarily keeps stdout open after this adapter exits.
        std::process::Command::new(std::env::current_exe().unwrap())
            .arg("hold-stdout")
            .spawn()
            .unwrap();
    }
    if mode == "extra" {
        println!("{{}}");
    }
    if mode == "failed_exit" {
        std::process::exit(2);
    }
}
