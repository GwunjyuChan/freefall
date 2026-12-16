//! `rustfall mcp` (`cmd_mcp` in cli.py).

use std::process::ExitCode;
use std::sync::Arc;

use rustfall_config::{Env, ProcessEnv};
use rustfall_mcp::{Bridge, ControlBridge, http};

pub async fn run(addr: Option<String>) -> Result<ExitCode, String> {
    let env = ProcessEnv;
    let port = match env.get("FREEFALL_PORT") {
        None => 8765,
        Some(p) => p
            .trim()
            .parse()
            .map_err(|_| format!("FREEFALL_PORT must be a port number, got {p:?}"))?,
    };
    let bridge: Arc<dyn Bridge> = Arc::new(ControlBridge::for_port(port).map_err(|e| e.to_string())?);
    let Some(addr) = addr else {
        rustfall_mcp::serve_stdio(bridge).await.map_err(|e| e.to_string())?;
        return Ok(ExitCode::SUCCESS);
    };
    let (host, port) = http::check_addr(&addr)?;
    let token = http::check_token(env.get("FREEFALL_MCP_TOKEN").as_deref())?;
    let listener = tokio::net::TcpListener::bind((host.as_str(), port))
        .await
        .map_err(|e| format!("cannot listen on {host}:{port}: {e}"))?;
    eprintln!(
        "MCP on http://{host}:{}/mcp",
        listener.local_addr().map_err(|e| e.to_string())?.port()
    );
    http::serve(listener, bridge, &token).await.map_err(|e| e.to_string())?;
    Ok(ExitCode::SUCCESS)
}
