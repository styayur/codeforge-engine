// Fixture programs for testing real command submission without a system toolchain
// for every language. Exit codes and argument checks are observed by the engine.
use std::{env, fs, path::Path, process::exit};

fn main() {
    let binary = env::current_exe().unwrap();
    let name = binary.file_stem().unwrap().to_str().unwrap();
    let args: Vec<_> = env::args().skip(1).collect();
    match name {
        "ruff" => {
            fs::write("ruff.count", (args.len() - 3).to_string()).unwrap();
            if Path::new("fail").exists() {
                exit(72);
            }
            if Path::new("broken").exists() {
                println!("bad response");
                return;
            }
            let path = Path::new(&args[3]);
            assert_eq!(path.extension().unwrap(), "py");
            assert!(path.is_file());
            println!(
                r#"[{{"code":"X999","message":"probe","filename":"{}","location":{{"row":1,"column":1}},"end_location":{{"row":1,"column":2}}}}]"#,
                path.file_name().unwrap().to_str().unwrap()
            );
            exit(1)
        }
        "cargo" => {
            assert_eq!(args[0], "clippy");
            if Path::new("fail").exists() {
                exit(73);
            }
            if Path::new("broken").exists() {
                println!("bad response");
                return;
            }
            println!(r#"{{"reason":"build-finished","success":true}}"#);
        }
        "go" => assert!(args == ["build", "./..."] || args == ["test", "./..."]),
        "cmake" => assert_eq!(args[0], "--build"),
        "ctest" => {
            assert_eq!(args[0], "--test-dir");
            assert_eq!(args.last().unwrap(), "--no-tests=error");
        }
        other => panic!("unexpected program {other}"),
    }
}
