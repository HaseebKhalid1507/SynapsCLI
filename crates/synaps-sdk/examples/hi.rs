//! Say "hi" to the agent and print its answer as it arrives.
//!
//! ```text
//! cargo run -p synaps-agent-sdk --example hi -- [--socket PATH] [--model M] [text]
//! ```
//!
//! Without `--socket` it uses your own running daemon.

#[cfg(unix)]
#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    match hi().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(unix)]
async fn hi() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write as _;
    use synaps_sdk::{Event, Synaps};

    let (mut socket, mut model, mut text) = (None, None, "hi".to_owned());
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => socket = args.next(),
            "--model" => model = args.next(),
            _ => text = arg,
        }
    }

    let synaps = match socket {
        Some(path) => Synaps::connect_socket(path).await?,
        None => Synaps::connect_running().await?,
    };
    let mut new = synaps.new_session(std::env::current_dir()?);
    if let Some(model) = model {
        new = new.model(model);
    }
    let chat = new.open().await?;

    let mut reply = chat.send(text).await?;
    while let Some(event) = reply.next().await {
        match event? {
            Event::Text(text) => {
                print!("{text}");
                std::io::stdout().flush()?;
            }
            Event::Done(usage) => {
                println!("\n[{} tokens in, {} out]", usage.input_tokens, usage.output_tokens);
            }
            _ => {}
        }
    }
    chat.close().await?;
    Ok(())
}

#[cfg(not(unix))]
fn main() {
    eprintln!("The SDK doesn't run on Windows yet.");
}
