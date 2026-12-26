//! The Buwiz server, or with `seed` its seed tool
//! ([`buwiz_cloud::account::seed`]), or with `bir` the BIR sign's manual
//! switch ([`buwiz_cloud::uptime::cli`]), or with `mail-try` a try of
//! Amazon SES ([`buwiz_cloud::account::ses::cli`]).

use std::process::ExitCode;

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("seed") {
        return Ok(buwiz_cloud::account::seed::cli(&args[1..]).await);
    }
    if args.first().map(String::as_str) == Some("bir") {
        return Ok(buwiz_cloud::uptime::cli::cli(&args[1..]).await);
    }
    if args.first().map(String::as_str) == Some("mail-try") {
        return Ok(buwiz_cloud::account::ses::cli().await);
    }
    buwiz_cloud::run().await?;
    Ok(ExitCode::SUCCESS)
}
