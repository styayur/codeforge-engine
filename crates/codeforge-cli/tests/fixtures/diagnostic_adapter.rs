// Standalone example adapter. Compile directly with rustc; no CodeForge crates.
use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;
use std::time::Duration;

fn main() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("hold-stdout")) {
        std::fs::write("adapter-descendant", "started").unwrap();
        std::thread::sleep(Duration::from_secs(5));
        std::fs::write("descendant-late", "survived").unwrap();
        return;
    }
    let path = PathBuf::from(std::env::args_os().next().unwrap());
    let mode = path.file_stem().unwrap().to_str().unwrap();
    assert_eq!(std::env::args_os().count(), 1);
    assert!(std::env::var_os("CODEFORGE_FIXTURE_SECRET").is_none());
    std::fs::write("adapter-started", mode).unwrap();

    if let Some(mode) = mode.strip_prefix("diag_") {
        diagnose(mode);
        return;
    }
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

fn diagnose(mode: &str) {
    let mut stdin = io::stdin().lock().take(6 * 65536 + 1024);
    let mut hello = String::new();
    stdin.read_line(&mut hello).unwrap();
    assert_eq!(
        hello,
        "{\"type\":\"diagnostic_hello\",\"adapter_id\":\"fixture\",\"supported_versions\":[1]}\n"
    );
    let id = if mode == "id" { "other" } else { "fixture" };
    let version = if mode == "version" { 2 } else { 1 };
    let capabilities = if mode == "capability" {
        "[]"
    } else {
        r#"["diagnostics"]"#
    };
    let mut stdout = io::stdout().lock();
    writeln!(stdout,
        r#"{{"type":"hello_ack","adapter_id":"{id}","version":{version},"capabilities":{capabilities}}}"#
    ).unwrap();
    stdout.flush().unwrap();
    let mut request = String::new();
    stdin.read_to_string(&mut request).unwrap();
    if request.is_empty() {
        return;
    }
    std::fs::write("adapter-received-source", "yes").unwrap();
    let (request_id, encoded) = request
        .strip_prefix("{\"type\":\"diagnose\",\"request_id\":\"")
        .and_then(|body| body.strip_suffix("\"}\n"))
        .and_then(|body| body.split_once("\",\"file_id\":\"source\",\"text\":\""))
        .expect("exactly one request with no workspace metadata");
    assert_eq!(request_id.len(), 32);
    assert!(
        request_id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    let text = decode_fixture_text(encoded);
    if mode == "tool_error" {
        writeln!(
            stdout,
            r#"{{"type":"tool_error","request_id":"{request_id}","code":"unsupported_source"}}"#
        )
        .unwrap();
        return;
    }
    if mode == "overflow" {
        stdout.write_all(&[b'x'; 65537]).unwrap();
        return;
    }
    // An ordinary static style rule: report the first trailing space.
    let Some(start) = text.bytes().enumerate().position(|(i, byte)| {
        byte == b' ' && matches!(text.as_bytes().get(i + 1), Some(b'\r' | b'\n') | None)
    }) else {
        writeln!(
            stdout,
            r#"{{"type":"diagnostics","request_id":"{request_id}","diagnostics":[]}}"#
        )
        .unwrap();
        return;
    };
    let end = start + 1;
    let finding = format!(
        r#"{{"id":"trailing-space","severity":"info","message":"Trailing space","file_id":"source","start_byte":{start},"end_byte":{end}}}"#
    );
    let second = match mode {
        "file" => finding
            .replace("\"source\"", "\"wrong\"")
            .replace("trailing-space", "second"),
        "bounds" => finding
            .replace(&format!("\"end_byte\":{end}"), "\"end_byte\":65536")
            .replace("trailing-space", "second"),
        "severity" => finding.replace("\"info\"", "\"fatal\""),
        "boundary" => finding
            .replace(&format!("\"start_byte\":{start}"), "\"start_byte\":1")
            .replace("trailing-space", "second"),
        "duplicate" => finding.clone(),
        _ => String::new(),
    };
    let mut diagnostics = vec![finding];
    if !second.is_empty() {
        diagnostics.push(second);
    }
    let request_id = if mode == "request" {
        "00000000000000000000000000000000"
    } else {
        request_id
    };
    write!(
        stdout,
        r#"{{"type":"diagnostics","request_id":"{request_id}","diagnostics":[{}]}}"#,
        diagnostics.join(",")
    )
    .unwrap();
    if mode != "missing_lf" {
        writeln!(stdout).unwrap();
    }
    if mode == "extra" {
        writeln!(stdout, "{{}}").unwrap();
    }
    stdout.flush().unwrap();
    if mode == "held_stdout" {
        std::process::Command::new(std::env::current_exe().unwrap())
            .arg("hold-stdout")
            .spawn()
            .unwrap();
    }
    if mode == "stall" {
        std::thread::sleep(Duration::from_secs(3));
        std::fs::write("adapter-late", "not stopped").unwrap();
    }
    if mode == "failed_exit" {
        std::process::exit(2);
    }
}

// Minimal decoder for the host's JSON string encoding, not a general JSON parser.
fn decode_fixture_text(encoded: &str) -> String {
    let mut chars = encoded.chars();
    let mut output = String::new();
    while let Some(ch) = chars.next() {
        output.push(match ch {
            '"' => panic!("unescaped quote"),
            '\\' => match chars.next().unwrap() {
                '"' => '"',
                '\\' => '\\',
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                'b' => '\x08',
                'f' => '\x0c',
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    char::from_u32(u32::from_str_radix(&hex, 16).unwrap()).unwrap()
                }
                _ => panic!("unexpected escape"),
            },
            ch => ch,
        });
    }
    output
}
