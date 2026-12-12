use std::sync::Arc;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let server = Arc::new(codeforge_mcp::Server::new());
    codeforge_mcp::run_stdio(move |request| {
        let server = Arc::clone(&server);
        async move { server.handle(request).await }
    })
    .await
}
