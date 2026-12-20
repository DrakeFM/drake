use rmcp::ServiceExt;

fn main() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    std::process::exit(rt.block_on(run()));
}

async fn run() -> i32 {
    let running = match drake_mcp::DrakeServer::new()
        .serve(rmcp::transport::stdio())
        .await
    {
        Ok(running) => running,
        Err(e) => {
            eprintln!("[drake-mcp] session init failed: {e}");
            return 1;
        }
    };
    match running.waiting().await {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("[drake-mcp] session ended with an error: {e}");
            1
        }
    }
}
