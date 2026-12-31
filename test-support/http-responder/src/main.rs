use std::{env, io, net::SocketAddr};

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let token = env::var("WAMN_RESPONDER_TOKEN")
        .map_err(|_| anyhow::anyhow!("WAMN_RESPONDER_TOKEN is required"))?;
    let address: SocketAddr = env::var("WAMN_RESPONDER_LISTEN")?.parse()?;
    let listener = tokio::net::TcpListener::bind(address).await?;
    wamn_http_responder::serve(
        listener,
        token,
        None,
        None,
        None,
        wamn_http_responder::Tokens::default(),
        io::stdout(),
    )
    .await?;
    Ok(())
}
