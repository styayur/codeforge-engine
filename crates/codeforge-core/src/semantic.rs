//! Opt-in, single-position LSP sessions. No server is chosen by the repository.
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use codeforge_protocol::CancellationToken;
use codeforge_protocol::path::{RelativePath, WorkspacePath};
use codeforge_verification::{
    Authorization, ScopedCommandSpec, VerificationError, run_stdio_session,
};
use codeforge_workspace::hash_bytes;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout};
use url::Url;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PositionQuery {
    pub path: PathBuf,
    pub line: u32,
    pub character: u32,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct Position {
    pub line: u32,
    pub character: u32,
}
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct Range {
    pub start: Position,
    pub end: Position,
}
#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct Location {
    pub path: String,
    pub range: Range,
}

#[derive(Debug, Serialize)]
pub struct Resolution {
    pub provider: &'static str,
    pub version: Option<String>,
    pub source_hash: String,
    pub definitions: Vec<Location>,
    pub references: Vec<Location>,
    pub omitted: usize,
}

#[async_trait]
pub trait SemanticProvider: Send + Sync {
    async fn resolve(
        &self,
        root: &Path,
        query: &PositionQuery,
        authorization: Authorization,
        cancel: CancellationToken,
    ) -> Result<Resolution, VerificationError>;
}

pub struct LanguageServer {
    rust: bool,
    program: PathBuf,
    args: Vec<String>,
}

fn host_file(name: &str) -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os(name)?);
    (path.is_absolute() && path.is_file() && path.to_str().is_some()).then_some(path)
}

impl LanguageServer {
    /// Host configuration only. An MCP caller cannot supply the command or arguments.
    pub fn configured(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()? {
            "rs" => Some(Self {
                rust: true,
                program: host_file("ERGONDESU_RUST_ANALYZER")?,
                args: vec![],
            }),
            "ts" | "tsx" => Some(Self {
                rust: false,
                program: host_file("ERGONDESU_NODE")?,
                args: vec![
                    host_file("ERGONDESU_TS_SERVER")?.to_str()?.to_owned(),
                    "--stdio".into(),
                ],
            }),
            _ => None,
        }
    }
}

fn invalid() -> io::Error {
    io::Error::from(ErrorKind::InvalidData)
}

fn uri(path: &Path) -> io::Result<Url> {
    Url::from_file_path(path).map_err(|_| invalid())
}

#[async_trait]
impl SemanticProvider for LanguageServer {
    async fn resolve(
        &self,
        root: &Path,
        query: &PositionQuery,
        authorization: Authorization,
        cancel: CancellationToken,
    ) -> Result<Resolution, VerificationError> {
        let root = root.canonicalize()?;
        RelativePath::parse(&query.path).map_err(|_| invalid())?;
        let file = WorkspacePath::bind(&root, &query.path).map_err(|_| invalid())?;
        let path = file.absolute();
        let spec = ScopedCommandSpec::new(&self.program, self.args.clone(), &root)
            .with_policy_root(&root)
            .with_authorization(authorization)
            .with_cancellation(cancel)
            .timeout(Duration::from_secs(30))
            .env("CARGO_NET_OFFLINE", "true");
        run_stdio_session(spec, |input, output| {
            exchange(input, output, self.rust, &root, path, query)
        })
        .await
    }
}

async fn exchange(
    input: ChildStdin,
    output: ChildStdout,
    rust: bool,
    root: &Path,
    path: &Path,
    query: &PositionQuery,
) -> io::Result<Resolution> {
    let mut server = Session {
        input,
        output: BufReader::new(output),
        ready: false,
    };
    let mut source = String::new();
    tokio::fs::File::open(path)
        .await?
        .take(1024 * 1024 + 1)
        .read_to_string(&mut source)
        .await?;
    if source.len() > 1024 * 1024
        || source
            .lines()
            .nth(query.line as usize)
            .is_none_or(|line| query.character as usize >= line.encode_utf16().count())
    {
        return Err(invalid());
    }
    let source_hash = hash_bytes(source.as_bytes());
    let document = uri(path)?.to_string();
    let language = if rust {
        "rust"
    } else if path.extension().is_some_and(|x| x == "tsx") {
        "typescriptreact"
    } else {
        "typescript"
    };
    let root_uri = uri(root)?.to_string();
    let options = if rust {
        json!({"cargo":{"sysroot":null,"buildScripts":{"enable":false}},"procMacro":{"enable":false},"checkOnSave":false,"cachePriming":{"enable":false}})
    } else {
        json!({"disableAutomaticTypingAcquisition":true,"tsserver":{"useSyntaxServer":"never"}})
    };
    let info=server.call(1,"initialize",json!({
                "processId":std::process::id(),"rootUri":root_uri,
                "workspaceFolders":[{"name":"workspace","uri":root_uri}],
                "initializationOptions":options,
                "capabilities":{"experimental":{"serverStatusNotification":true},"textDocument":{"definition":{},"references":{}}}
            })).await?;
    server
        .send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}))
        .await?;
    server.send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":document,"version":1,"languageId":language,"text":source}}})).await?;
    while rust && !server.ready {
        server.next().await?;
    }
    let mut params = json!({"textDocument":{"uri":document},"position":{"line":query.line,"character":query.character}});
    let defs = server
        .call(2, "textDocument/definition", params.clone())
        .await?;
    params["context"] = json!({"includeDeclaration":false});
    let refs = server.call(3, "textDocument/references", params).await?;
    let mut omitted = 0;
    let definitions = locations(root, defs, &mut omitted)?;
    let references = locations(root, refs, &mut omitted)?;
    if definitions.is_empty() {
        return Err(io::Error::from(ErrorKind::NotFound));
    }
    let mut current = Vec::new();
    tokio::fs::File::open(path)
        .await?
        .take(source.len() as u64 + 1)
        .read_to_end(&mut current)
        .await?;
    if current != source.as_bytes() {
        return Err(io::Error::from(ErrorKind::InvalidData));
    }
    Ok(Resolution {
        provider: if rust {
            "rust-analyzer"
        } else {
            "typescript-language-server"
        },
        version: info
            .pointer("/serverInfo/version")
            .and_then(Value::as_str)
            .map(|v| v.chars().take(80).collect()),
        source_hash,
        definitions,
        references,
        omitted,
    })
}

fn locations(root: &Path, result: Value, omitted: &mut usize) -> io::Result<Vec<Location>> {
    let items = match result {
        Value::Null => vec![],
        Value::Array(items) => items,
        item => vec![item],
    };
    let mut out = Vec::new();
    for item in items {
        let url = Url::parse(item["uri"].as_str().ok_or_else(invalid)?).map_err(|_| invalid())?;
        let range = serde_json::from_value(item["range"].clone())?;
        let Some(path) = url
            .to_file_path()
            .ok()
            .and_then(|p| WorkspacePath::bind(root, &p).ok())
        else {
            *omitted += 1;
            continue;
        };
        let Some(relative) = path
            .absolute()
            .strip_prefix(root)
            .ok()
            .and_then(Path::to_str)
        else {
            *omitted += 1;
            continue;
        };
        if out.len() >= 256 || !path.absolute().is_file() {
            *omitted += 1;
            continue;
        }
        let location = Location {
            path: relative.replace('\\', "/"),
            range,
        };
        if !out.contains(&location) {
            out.push(location)
        }
    }
    Ok(out)
}

struct Session {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    ready: bool,
}

impl Session {
    async fn send(&mut self, message: Value) -> io::Result<()> {
        let body = serde_json::to_vec(&message)?;
        self.input
            .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
            .await?;
        self.input.write_all(&body).await?;
        self.input.flush().await
    }
    async fn next(&mut self) -> io::Result<Value> {
        let mut size = None;
        let mut header = Vec::new();
        loop {
            let start = header.len();
            let count = (&mut self.output)
                .take(8193)
                .read_until(b'\n', &mut header)
                .await?;
            if count == 0 || header.len() > 8192 {
                return Err(invalid());
            }
            let line = std::str::from_utf8(&header[start..])
                .map_err(|_| invalid())?
                .trim();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                if size.is_some() {
                    return Err(invalid());
                }
                size = Some(value.trim().parse::<usize>().map_err(|_| invalid())?);
            }
        }
        let mut bytes = vec![0; size.filter(|s| *s <= 4 * 1024 * 1024).ok_or_else(invalid)?];
        self.output.read_exact(&mut bytes).await?;
        let msg: Value = serde_json::from_slice(&bytes)?;
        if msg["jsonrpc"] != "2.0" {
            return Err(invalid());
        }
        if msg["method"] == "experimental/serverStatus" {
            if msg["params"]["quiescent"] == true && msg["params"]["health"] == "error" {
                return Err(invalid());
            }
            self.ready = msg["params"]["quiescent"] == true;
        }
        if msg.get("method").is_some() && msg.get("id").is_some() {
            self.send(json!({"jsonrpc":"2.0","id":msg["id"],"error":{"code":-32601,"message":"Unsupported client request"}})).await?;
        }
        Ok(msg)
    }
    async fn call(&mut self, id: u32, method: &str, params: Value) -> io::Result<Value> {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        loop {
            let mut msg = self.next().await?;
            if msg.get("method").is_none() && msg["id"] == id {
                return msg.get_mut("result").map(Value::take).ok_or_else(invalid);
            }
        }
    }
}
