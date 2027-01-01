# synaps-agent-sdk

Put a Synaps agent into any app. The SDK is a client: your app talks to a
Synaps daemon, and the daemon runs the agent.

```text
your app -> synaps-sdk -> Synaps daemon -> agent
```

**Not released yet.** The API still changes. This first version connects to a
daemon that is already running, opens a session, sends one message at a time
and streams the reply. Linux and macOS.

```rust
let synaps = Synaps::connect_running().await?;
let chat = synaps.new_session("/path/to/a/folder").open().await?;
let mut reply = chat.send("hi").await?;
while let Some(event) = reply.next().await {
    if let Event::Text(text) = event? {
        print!("{text}");
    }
}
```

Try it with `cargo run -p synaps-agent-sdk --example hi`.

- **The daemon's settings apply.** Login, model, tools and plugins are the
  daemon's. On your own daemon the agent has your tools, so don't put it in
  front of other people.
- **Approvals are denied.** Nothing can ask the user yet.
- **Dropping a `Reply` stops the turn.** Dropping the `Session` ends it in the
  daemon; the saved conversation stays.
- **Any async runtime, or none.** The SDK runs its own thread. A frame loop
  can call `try_next()` instead of awaiting.
