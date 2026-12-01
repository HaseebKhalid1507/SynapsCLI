//! Input handling — keyboard events, cursor movement, paste, mouse scroll.

use std::sync::Arc;

use super::app::{App, ChatMessage};
use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use synaps_cli::skills::registry::CommandRegistry;

/// What the event loop should do after processing input.
pub(super) enum InputAction {
    /// Nothing special — continue the loop.
    None,
    /// User submitted text (non-slash) — contains the raw input string.
    Submit(String),
    /// User submitted a slash command — (resolved_cmd, arg).
    SlashCommand(String, String),
    /// User submitted input while streaming — contains the raw input string.
    StreamingInput(String),
    /// Enter in a worker view: steer that subagent with the text.
    SubagentSteer { handle_id: String, text: String },
    /// Start the quit animation.
    Quit,
    /// Abort the current stream (Esc during streaming).
    Abort,
    /// Settings modal requested an apply — (key, value).
    SettingsApply(&'static str, String),
    /// Models modal requested switching to a runtime model id.
    ModelsApply(String),
    /// Models modal "trust" action → `Set{GrantWorkerModel}` (result ignored,
    /// as the direct `grant_worker_model` call was).
    GrantWorkerModel(String),
    /// Effort lightbox requested applying a reasoning level (string form).
    /// The dispatch arm re-checks streaming + exact-model validity
    /// (`effort::apply_guard`) before any mutation/persist.
    EffortApply(super::effort::EffortApply),
    /// /sessions modal asked for a daemon pin/close (spawned by dispatch).
    SessionsOp(super::sessions::SessionsOp),
    /// /sessions Past tab: deep search / rename on a blocking task.
    SessionsPast(super::sessions::past::PastCmd),
    /// Copy text to the system clipboard (/sessions `y copy id`).
    CopyText(String),
    /// Models modal requested expanding provider models.
    ModelsExpandProvider(String),
    /// Plugins modal emitted an outcome — handled in the async main loop
    /// because most variants perform async I/O (network, filesystem).
    PluginsOutcome(super::plugins::InputOutcome),
    /// /help find lightbox emitted an outcome.
    HelpFindOutcome,
    /// Settings modal asked to open the plugins marketplace as a nested overlay.
    OpenPluginsMarketplace,
    PingModels,
    /// Open a plugin-owned custom settings editor via `settings.editor.open`.
    PluginEditorOpen {
        plugin_id: String,
        category: String,
        field: String,
    },
    /// Forward a keypress to the active plugin-owned custom settings editor.
    PluginEditorKey {
        plugin_id: String,
        category: String,
        field: String,
        key: crossterm::event::KeyEvent,
    },
}

/// Process a crossterm Event and return what the main loop should do.
///
/// P7.8: modal routing is now FULLY stack-driven. `handle_event` dispatches on
/// `modal_stack.top()`: the empty-stack `Chat` case is the base pane
/// (`handle_event_inner`), every modal has its own stack-routed pane handler,
/// and the async SecretPrompt is folded in (§5). The legacy if-let modal chain
/// is gone. BOTH the base path and every pane-handler path (including their pop
/// paths) converge on `action` so the debug-only stack/app sync tripwire always
/// runs afterwards.
pub(super) fn handle_event(
    mut event: Event,
    app: &mut App,
    runtime: &impl agent_engine::session::RuntimeRead,
    streaming: bool,
    registry: &Arc<CommandRegistry>,
    keybinds: &synaps_cli::skills::keybinds::KeybindRegistry,
    scroll_lines: u16,
) -> InputAction {
    // Key-release filter: Windows' console (and any terminal negotiating the
    // kitty keyboard protocol) delivers BOTH Press and Release events for
    // every keystroke; Unix legacy input delivers Press only. The chat
    // textarea already ignores Release internally (tui-textarea), but the
    // modal pane handlers below act on raw `Event::Key` — without this gate
    // every keypress in /models, /settings, etc. fires twice on Windows.
    // Repeat is deliberately kept (held-key navigation).
    // Windows also delivers a character that is not on the keyboard layout
    // (pasted text, `“`, `→`, Alt+numpad) as a lone Release, and an AltGr
    // character (`@`, `{`, `€` on many layouts) as Ctrl+Alt: `win_keys`
    // turns both back into the plain keypress they stand for.
    if let Event::Key(k) = event {
        if cfg!(windows) {
            let now = std::time::Instant::now();
            app.alt_codes.observe(&k, now);
            if let Some(press) = app.alt_codes.release_as_press(&k, now) {
                event = Event::Key(press);
            }
            if let Event::Key(k) = &mut event {
                super::win_keys::altgr_as_text(k);
            }
        }
        if matches!(event, Event::Key(k) if k.kind == crossterm::event::KeyEventKind::Release) {
            return InputAction::None;
        }
    }

    // Smooth streaming: scroll, Ctrl+O, Esc, a click or drag act on the whole
    // transcript — show what is still queued first (typing does not).
    if app.modal_stack.top() == super::focus::PaneId::Chat
        && super::stream_handler::reveal::input_flushes(&event)
    {
        app.flush_reveal();
    }

    // P7.8: stack-driven routing — one arm per pane, no fall-through chain.
    // `Chat` (empty stack) is the base pane; every modal + the folded-in
    // SecretPrompt has its own handler. The match is exhaustive over `PaneId`.
    let action = match app.modal_stack.top() {
        super::focus::PaneId::Chat => {
            handle_event_inner(event, app, streaming, registry, keybinds, scroll_lines)
        }
        super::focus::PaneId::HelpFind => route_help_find(event, app),
        super::focus::PaneId::Effort => route_effort(event, app),
        super::focus::PaneId::Sessions => route_sessions(event, app),
        super::focus::PaneId::Models => route_models(event, app, runtime),
        super::focus::PaneId::Plugins => route_plugins(event, app),
        super::focus::PaneId::Settings => route_settings(event, app, runtime, registry),
        super::focus::PaneId::PluginEditor => route_settings(event, app, runtime, registry),
        super::focus::PaneId::SecretPrompt => route_secret_prompt(event, app),
    };

    // Stack/app-field sync tripwire (§3 contract 4) — debug/test builds only.
    // Runs after BOTH the chain path and the pane-handler pop path, so a missed
    // push/pop fails the harness loudly instead of misrouting silently.
    #[cfg(debug_assertions)]
    super::focus::debug_assert_stack_sync(app);

    action
}

/// Base Chat pane handler: keyboard / mouse / paste for the transcript + input
/// box. Reached from `handle_event` when `modal_stack.top() == Chat` (empty
/// stack). All modals — and the async secret prompt — are stack-routed via
/// their own pane handlers (P7.8); the legacy if-let modal chain no longer
/// exists, so `runtime` (its sole ex-consumer was the settings arm, now in
/// `route_settings`) is no longer threaded here.
fn handle_event_inner(
    event: Event,
    app: &mut App,
    streaming: bool,
    registry: &Arc<CommandRegistry>,
    keybinds: &synaps_cli::skills::keybinds::KeybindRegistry,
    scroll_lines: u16,
) -> InputAction {
    if matches!(event, Event::Key(_) | Event::Paste(_)) {
        let now = app.clock.now();
        app.prompt_clock.touch(now);
    }
    match event {
        Event::Key(key) => handle_key(key, app, streaming, registry, keybinds),
        Event::Mouse(mouse) => handle_mouse(mouse, app, scroll_lines),
        Event::Paste(text) => {
            // Suppress paste events that fire immediately after a right-click copy.
            // Some terminals send both a Mouse(Down(Right)) AND an Event::Paste
            // when the user right-clicks, causing unintended paste into the input box.
            if let Some(deadline) = app.suppress_paste_until {
                if app.clock.now() < deadline {
                    app.suppress_paste_until = None;
                    return InputAction::None;
                }
                app.suppress_paste_until = None;
            }
            const MAX_PASTE_CHARS: usize = 100_000;
            // Paste is allowed regardless of streaming state — typing into the
            // input during streaming already works (queued submit), so paste
            // must behave the same. Previously gated on !streaming, which
            // silently ate pastes into an empty input mid-stream.
            let text = if text.chars().count() > MAX_PASTE_CHARS {
                let truncated: String = text.chars().take(MAX_PASTE_CHARS).collect();
                app.push_msg(ChatMessage::System(format!(
                    "Paste truncated to {} chars (was {})",
                    MAX_PASTE_CHARS,
                    text.chars().count()
                )));
                truncated
            } else {
                text
            };
            if app.input_before_paste.is_none() {
                app.input_before_paste = Some(app.input_text());
            }
            // Terminals (and tmux) convert \n to \r inside bracketed paste —
            // normalize so multi-line pastes actually become multiple lines.
            let text = text.replace("\r\n", "\n").replace('\r', "\n");
            app.insert_at_cursor(&text);
            app.pasted_char_count += text.chars().count();
            InputAction::None
        }
        _ => InputAction::None,
    }
}

/// Handle mouse events: scroll, text selection (left drag), right-click copy/paste.
fn handle_mouse(
    mouse: crossterm::event::MouseEvent,
    app: &mut App,
    scroll_lines: u16,
) -> InputAction {
    // Selection events may need to promote a demoted slot on demand (P11
    // lock L3: wheel + click in one input batch maps into rows demoted as of
    // the last frame). The re-render crosses the seam via RenderCtx, same as
    // the draw path — field borrows are disjoint from `app.transcript`.
    // A click on a tray row opens that worker's view.
    if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
        if let Some(i) = super::subagent_tray::row_at(
            app.tray_area,
            app.subagents.len(),
            mouse.column,
            mouse.row,
        ) {
            let sa = &app.subagents[i];
            let c = super::watch::Candidate {
                handle_id: format!("sa_{}", sa.id),
                subagent_id: sa.id,
                agent_name: sa.name.clone(),
            };
            super::watch::focus_worker(app, &c, std::time::Instant::now());
            return InputAction::None;
        }
    }
    // The focused thread renders with its own label and liveness (a
    // watched worker's, not main's) — same as the draw path.
    let banner = super::watch::banner(app);
    let ctx = super::transcript::RenderCtx {
        spinner_frame: app.spinner_frame,
        streaming: match &banner {
            Some(b) => matches!(b.status.as_str(), "running" | "connecting"),
            None => app.streaming,
        },
        agent_name: banner.as_ref().map_or(app.agent_name.as_str(), |b| b.agent_name.as_str()),
    };
    // Scroll + selection act on the FOCUSED thread (main or a watched
    // subagent); other threads' views never move.
    let view = super::threads::active_mut(&mut app.transcript, &mut app.threads);
    match mouse.kind {
        // Wheel scroll no longer clears the selection (P10 lock L4):
        // endpoints are content-relative, so the selection scrolls with the
        // content and the highlight clamps to the window. Keypresses still
        // clear (handle_key top) — including Shift+Up/Down keyboard scroll.
        MouseEventKind::ScrollUp => {
            view.scroll_up(scroll_lines);
        }
        MouseEventKind::ScrollDown => {
            view.scroll_down(scroll_lines);
        }

        // Left-click starts a new selection (clears any existing one)
        MouseEventKind::Down(MouseButton::Left) => {
            // Only start selection if click is inside the message area
            if view.hit_test(mouse.column, mouse.row) {
                view.selection_begin(mouse.column, mouse.row, &ctx);
            } else {
                view.clear_selection();
            }
        }

        // Left-drag extends the selection (no-op without an anchor)
        MouseEventKind::Drag(MouseButton::Left) => {
            view.selection_drag(mouse.column, mouse.row, &ctx);
        }

        // Left-release finalizes the selection (click == anchor ⇒ clear)
        MouseEventKind::Up(MouseButton::Left) => {
            view.selection_release(mouse.column, mouse.row, &ctx);
        }

        // Right-click: copy if selection exists, paste if not
        MouseEventKind::Down(MouseButton::Right) => {
            if view.has_selection() {
                // Copy selected text to clipboard — right-click with selection is COPY ONLY.
                // Take the text and clear the selection while `view` is
                // borrowed, then report through the App.
                let copied = view.selected_text();
                view.clear_selection();
                if let Some(text) = copied {
                    copy_to_clipboard(&text);
                    // Reported in the thread the user copied from.
                    super::watch::notice(app, format!("Copied {} chars", text.chars().count()));
                }
                // Suppress any terminal-generated paste event that follows this right-click
                app.suppress_paste_until =
                    Some(app.clock.now() + std::time::Duration::from_millis(150));
            } else {
                // No selection — paste from clipboard at cursor position
                if let Some(text) = paste_from_clipboard() {
                    if !text.is_empty() {
                        if app.input_before_paste.is_none() {
                            app.input_before_paste = Some(app.input_text());
                        }
                        app.insert_at_cursor(&text);
                        app.pasted_char_count += text.chars().count();
                    }
                }
                // Suppress the terminal-generated paste event that follows this right-click
                app.suppress_paste_until =
                    Some(app.clock.now() + std::time::Duration::from_millis(150));
            }
        }

        _ => {}
    }
    InputAction::None
}

/// Copy text to system clipboard. Uses a singleton background thread that
/// holds one clipboard handle for the lifetime of the app. New copies replace
/// the previous content atomically — no thread accumulation, no races.
pub(crate) fn copy_to_clipboard(text: &str) {
    use std::sync::{mpsc, OnceLock};
    static TX: OnceLock<mpsc::Sender<String>> = OnceLock::new();
    let sender = TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            let Ok(mut clipboard) = arboard::Clipboard::new() else {
                return;
            };
            while let Ok(text) = rx.recv() {
                let _ = clipboard.set_text(&text);
            }
        });
        tx
    });
    let _ = sender.send(text.to_string());
}

/// Read text from system clipboard. Returns None if clipboard is empty or inaccessible.
fn paste_from_clipboard() -> Option<String> {
    if let Ok(mut clipboard) = arboard::Clipboard::new() {
        if let Ok(text) = clipboard.get_text() {
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}

/// Handle a key event on the base Chat pane.
///
/// Interception contract (hybrid plan §3.2): app-level keys — quit, abort,
/// submit, tab-completion, transcript scroll, Ctrl-O, Ctrl-U (clear whole
/// buffer), history-at-edges Up/Down (§3.3) — are matched here with today's
/// exact semantics. Every other editing key is forwarded to the TextArea
/// editor, which is the sole input-buffer state.
fn handle_key(
    key: crossterm::event::KeyEvent,
    app: &mut App,
    streaming: bool,
    registry: &Arc<CommandRegistry>,
    keybinds: &synaps_cli::skills::keybinds::KeybindRegistry,
) -> InputAction {
    let (code, modifiers) = (key.code, key.modifiers);
    // Clear text selection on any keypress (typing dismisses selection)
    super::threads::active_mut(&mut app.transcript, &mut app.threads).clear_selection();
    // Any non-Tab key resets the tab-completion cycle state. (Tab handler
    // below returns early after setting its own cycle state.)
    if !matches!(code, KeyCode::Tab) {
        app.tab_cycle = None;
    }

    // Plugin/user keybinds — check before core binds, but only when not streaming
    if !streaming {
        // Trace modifier-heavy or special keys to help debug "key X not
        // working" issues across terminals. Plain typing isn't logged.
        let traceable = matches!(code, KeyCode::F(_))
            || modifiers.contains(KeyModifiers::CONTROL)
            || modifiers.contains(KeyModifiers::ALT);
        if traceable {
            tracing::info!(?code, ?modifiers, "key event received in chatui input");
        }
        if let Some(bind) = keybinds.match_key(code, modifiers) {
            use synaps_cli::skills::keybinds::KeybindAction;
            return match &bind.action {
                KeybindAction::SlashCommand(cmd) => {
                    let parts: Vec<&str> = cmd.splitn(2, ' ').collect();
                    let resolved = super::commands::resolve_prefix(
                        parts[0],
                        &super::commands::all_commands_with_skills(registry),
                    );
                    InputAction::SlashCommand(resolved, parts.get(1).unwrap_or(&"").to_string())
                }
                KeybindAction::LoadSkill(skill) => {
                    InputAction::SlashCommand("load".to_string(), skill.clone())
                }
                // In a worker view the prompt goes to that worker, or is
                // refused there; never submitted to main (prG R2).
                KeybindAction::InjectPrompt(text) if super::watch::focused(app).is_some() => {
                    match super::watch::steer_target(app) {
                        Some(Ok(handle_id)) => InputAction::SubagentSteer {
                            handle_id,
                            text: text.clone(),
                        },
                        Some(Err(reason)) => {
                            super::watch::steer_unavailable(app, reason);
                            InputAction::None
                        }
                        None => InputAction::None,
                    }
                }
                KeybindAction::InjectPrompt(text) => InputAction::Submit(text.clone()),
                KeybindAction::Disabled => InputAction::None,
                KeybindAction::RunScript { .. } => {
                    // TODO: execute script and inject output
                    InputAction::None
                }
            };
        }
    }
    // Subagent thread views (super::watch). Ctrl-↑/↓ and Alt-↑/↓ (macOS
    // takes Ctrl-↑/↓ for Mission Control) are reserved core keys (never
    // plugin-bindable); they must precede the history arms below, which
    // match Up/Down with any modifier.
    let watching = super::watch::focused(app).is_some();
    match (code, modifiers) {
        (KeyCode::Up | KeyCode::Down, KeyModifiers::CONTROL | KeyModifiers::ALT) => {
            let step = if code == KeyCode::Up {
                super::watch::Step::Up
            } else {
                super::watch::Step::Down
            };
            super::watch::switch(app, step, std::time::Instant::now());
            return InputAction::None;
        }
        // Esc in a worker view returns to main — it never aborts main's turn.
        (KeyCode::Esc, _) if watching => {
            super::watch::leave_on_esc(app, std::time::Instant::now());
            return InputAction::None;
        }
        // ...nor does a double-tapped second Esc right after.
        (KeyCode::Esc, _)
            if streaming && super::watch::esc_guarded(app, std::time::Instant::now()) =>
        {
            return InputAction::None;
        }
        // Shift/Alt-Enter in a worker view only ever add a line: while main
        // streams, the arms below would send the text to MAIN (04-tui I1).
        (KeyCode::Enter, m) if watching && m.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) => {
            app.editor.insert_newline();
            return InputAction::None;
        }
        // Enter with text in a worker view steers that worker (`//text` as
        // `/text`); slash commands still run as usual.
        (KeyCode::Enter, _)
            if watching
                && !app.input_is_empty()
                && (!app.input_first_line().starts_with('/')
                    || super::commands::slash_escaped(app.input_first_line()).is_some()) =>
        {
            match super::watch::steer_target(app) {
                Some(Ok(handle_id)) => return process_subagent_steer(app, handle_id),
                Some(Err(reason)) => super::watch::steer_unavailable(app, reason),
                None => super::watch::steer_unavailable(app, "this view has no subagent to steer".into()),
            }
            return InputAction::None;
        }
        // While main streams, an unknown `/word` is answered here, not in
        // main's transcript; idle, a `/` with no command word would be sent
        // to main as a prompt (prG R1). In a worker view both are refused
        // there instead.
        // Idle, a non-empty unknown `/word` still goes to the session (a
        // newer daemon's command), and its answer lands in this view.
        (KeyCode::Enter, _)
            if watching
                && !slash_is_known(app, registry)
                && (streaming || slash_word(app).is_empty()) =>
        {
            let word = app.input_first_line().split_whitespace().next().unwrap_or("/").to_string();
            let answer = if streaming {
                super::commands::not_checked_mid_turn(word.strip_prefix('/').unwrap_or(&word))
            } else {
                format!("unknown command: {word}")
            };
            super::watch::notice(app, answer);
            return InputAction::None;
        }
        // Staged attachments are main's; an empty Enter here never sends them.
        (KeyCode::Enter, _) if watching && app.input_is_empty() => {
            if !app.pending_attachments.is_empty() {
                super::watch::notice(
                    app,
                    "attachments go to the main thread \u{2014} Esc, then Enter sends them".into(),
                );
            }
            return InputAction::None;
        }
        _ => {}
    }
    match (code, modifiers) {
        (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
            // E-P8: Ctrl-C while the driver is armed → stop automation
            // (actor revokes on `Cancel`), not quit. Cancellation of the
            // grant outranks the quit binding while armed.
            if app.driver_ui.is_armed() {
                return InputAction::Abort;
            }
            return InputAction::Quit;
        }
        // E-P8: Esc while armed (even when NOT streaming) → stop automation.
        (KeyCode::Esc, _) if streaming || app.driver_ui.is_armed() => {
            return InputAction::Abort;
        }
        (KeyCode::Enter, KeyModifiers::SHIFT) if !streaming => {
            app.editor.insert_newline();
        }
        // Alt-Enter: same as Shift-Enter. Legacy terminals (and tmux) encode
        // it as ESC+CR, which survives everywhere — Shift-Enter needs the
        // kitty keyboard protocol and often arrives as plain Enter.
        (KeyCode::Enter, KeyModifiers::ALT) if !streaming => {
            app.editor.insert_newline();
        }
        (KeyCode::Enter, _) if !streaming && !app.input_is_empty() => {
            return process_submit(app, registry);
        }
        // Enter with empty buffer but staged attachments → attachment-only submit.
        (KeyCode::Enter, _) if !streaming && app.input_is_empty() && !app.pending_attachments.is_empty() => {
            return process_submit_attachment_only(app);
        }
        (KeyCode::Enter, _) if streaming && !app.input_is_empty() => {
            return process_streaming_submit(app);
        }
        // Enter that matched none of the above (empty buffer) stays a no-op.
        // It must NOT reach the editor, which would insert a newline.
        (KeyCode::Enter, _) => {}
        (KeyCode::Tab, _)
            if app.input_first_line().starts_with('/') && app.input_first_line().len() > 1 =>
        {
            if open_help_find_for_ambiguous_slash(app, registry) {
                return InputAction::HelpFindOutcome;
            }
            handle_tab_complete(app, registry);
            // Skip the tab_cycle reset below — we just set it.
            return InputAction::None;
        }
        // Tab outside slash-completion was a no-op before; the editor would
        // insert a literal tab char. Keep the no-op.
        (KeyCode::Tab, _) => {}
        // Esc outside streaming: no-op, never forwarded.
        (KeyCode::Esc, _) => {}
        // Ctrl-U clears the WHOLE buffer (today's semantics). This shadows the
        // fork's own Ctrl-U binding (undo) — so undo/redo get explicit,
        // conventional binds below.
        (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
            app.clear_input();
        }
        // Undo/redo: the fork's defaults (Ctrl-U undo) are shadowed/unmapped;
        // bind the conventional keys explicitly. Ctrl-R also reaches the
        // editor's redo via the catch-all.
        (KeyCode::Char('z'), KeyModifiers::CONTROL) => {
            app.editor.undo();
        }
        (KeyCode::Char('y'), KeyModifiers::CONTROL) => {
            app.editor.redo();
        }
        (KeyCode::Char('o'), KeyModifiers::CONTROL) => {
            // Store-owned toggle invalidates internally (locked decision #1);
            // App only signals the frame scheduler.
            let view = super::threads::active_mut(&mut app.transcript, &mut app.threads);
            view.set_show_full_output(!view.show_full_output());
            app.request_redraw();
        }
        // Alt-←/→ word jumps: the lib maps Alt-b/f and Ctrl-←/→ but leaves
        // plain Alt-←/→ unmapped — keep today's semantics via explicit moves.
        (KeyCode::Left, KeyModifiers::ALT) => {
            app.editor.move_cursor(tui_textarea::CursorMove::WordBack);
        }
        (KeyCode::Right, KeyModifiers::ALT) => {
            app.editor
                .move_cursor(tui_textarea::CursorMove::WordForward);
        }
        (KeyCode::Up, KeyModifiers::SHIFT) => {
            super::threads::active_mut(&mut app.transcript, &mut app.threads).scroll_up(1);
        }
        (KeyCode::Down, KeyModifiers::SHIFT) => {
            super::threads::active_mut(&mut app.transcript, &mut app.threads).scroll_down(1);
        }
        // Up/Down: history only at buffer edges (§3.3 DECIDED); inside a
        // multi-line buffer they move the cursor.
        (KeyCode::Up, _) if app.editor.cursor().0 == 0 => {
            app.history_up();
        }
        (KeyCode::Up, _) => {
            app.editor.input(key);
        }
        (KeyCode::Down, _) if app.editor.cursor().0 + 1 >= app.editor.lines().len() => {
            app.history_down();
        }
        (KeyCode::Down, _) => {
            app.editor.input(key);
        }
        // Everything else — chars, Backspace/Delete, ←/→, Home/End,
        // Ctrl-A/E/W/K, Alt-Backspace, undo/redo — is the editor's job.
        _ => {
            app.editor.input(key);
        }
    }
    InputAction::None
}

/// Whether the input is a `/command` the streaming dispatch would run or
/// refuse, rather than answer as unknown (the same resolution as
/// `dispatch`'s `StreamingInput` arm). Non-slash input: true.
fn slash_is_known(app: &App, registry: &Arc<CommandRegistry>) -> bool {
    if !app.input_first_line().starts_with('/') {
        return true;
    }
    let raw = slash_word(app);
    if raw.is_empty() {
        return false;
    }
    let streaming = super::commands::to_owned_commands(super::commands::STREAMING_COMMANDS);
    if super::commands::is_streaming_command(&super::commands::resolve_prefix(raw, &streaming)) {
        return true;
    }
    let all = super::commands::all_commands_with_skills(registry);
    let resolved = super::commands::resolve_prefix(raw, &all);
    all.contains(&resolved)
}

/// The command word of `/word args` (empty for a bare `/`).
fn slash_word(app: &App) -> &str {
    let rest = app.input_first_line().strip_prefix('/').unwrap_or("");
    if rest.starts_with(char::is_whitespace) {
        return "";
    }
    rest.split_whitespace().next().unwrap_or("")
}

/// User pressed Enter with non-empty input while not streaming.
fn process_submit(app: &mut App, registry: &Arc<CommandRegistry>) -> InputAction {
    let now = app.clock.now();
    app.prompt_clock.sent(now);
    if app.transcript.is_empty() {
        app.logo_dismiss_t = Some(0.001);
    }
    let input = app.input_text();
    app.input_history.push(input.clone());
    app.history_index = None;
    app.input_stash.clear();
    app.clear_input();
    // Typed in a worker view, it is a command: main keeps its place (I2).
    if super::watch::focused(app).is_none() {
        app.transcript.scroll_to_bottom();
    }

    if let Some(text) = super::commands::slash_escaped(&input) {
        InputAction::Submit(text.to_string())
    } else if input.starts_with('/') && input.len() > 1 {
        let parts: Vec<&str> = input[1..].splitn(2, char::is_whitespace).collect();
        let raw_cmd = parts[0];
        let arg = parts.get(1).map(|s| s.trim()).unwrap_or("").to_string();
        let commands = super::commands::all_commands_with_skills(registry);
        let cmd = super::commands::resolve_prefix(raw_cmd, &commands);
        InputAction::SlashCommand(cmd, arg)
    } else {
        InputAction::Submit(input)
    }
}

/// User pressed Enter with empty input but staged attachments.
fn process_submit_attachment_only(app: &mut App) -> InputAction {
    let now = app.clock.now();
    app.prompt_clock.sent(now);
    if app.transcript.is_empty() {
        app.logo_dismiss_t = Some(0.001);
    }
    app.transcript.scroll_to_bottom();
    InputAction::Submit(String::new())
}

/// User pressed Enter with non-empty input while streaming.
fn process_streaming_submit(app: &mut App) -> InputAction {
    let now = app.clock.now();
    app.prompt_clock.sent(now);
    let input = app.input_text();
    app.input_history.push(input.clone());
    app.history_index = None;
    app.input_stash.clear();
    app.clear_input();
    app.input_before_paste = None;
    app.pasted_char_count = 0;

    InputAction::StreamingInput(input)
}

/// Enter in a worker view: same input bookkeeping as a submit, but the text
/// goes to the watched subagent.
fn process_subagent_steer(app: &mut App, handle_id: String) -> InputAction {
    let typed = app.input_text();
    let text = super::commands::slash_escaped(&typed)
        .unwrap_or(&typed)
        .to_string();
    app.input_history.push(typed);
    app.history_index = None;
    app.input_stash.clear();
    app.clear_input();
    app.input_before_paste = None;
    app.pasted_char_count = 0;
    InputAction::SubagentSteer { handle_id, text }
}

/// P7.4 stack-routed pane handler for the `/help find` lightbox.
///
/// Performs exactly what the deleted legacy chain arm did (byte-identical
/// dispatch to `help_find::handle_event`), and additionally POPS the modal
/// stack when the lightbox closes — keeping `modal_stack.contains(HelpFind)`
/// in sync with `app.help_find.is_some()` (asserted by
/// `debug_assert_stack_sync`). Returns the loop's existing `InputAction`
/// directly: help_find never coexists with another modal (§6), so no
/// `PaneOutcome` indirection is required.
fn route_help_find(event: Event, app: &mut App) -> InputAction {
    // Invariant (checked by the tripwire): top() == HelpFind ⇒ help_find is Some.
    let Some(state) = &mut app.help_find else {
        return InputAction::None;
    };
    if let Event::Key(key) = event {
        return match super::help_find::handle_event(state, key) {
            super::help_find::HelpFindAction::Close => {
                app.help_find = None;
                app.modal_stack.pop();
                InputAction::None
            }
            super::help_find::HelpFindAction::None => InputAction::HelpFindOutcome,
        };
    }
    InputAction::None
}

/// Stack-routed pane handler for the `/effort` lightbox.
///
/// Outcome translation mirrors `route_models`: `Close` → clear field + pop
/// (cancel — nothing applied); `Apply` → clear field + pop, then defer the
/// guarded apply to the async loop (`InputAction::EffortApply`); `None` →
/// consumed. The modal closes on BOTH paths, so the race-safe apply decision
/// lives entirely in the dispatch guard.
fn route_effort(event: Event, app: &mut App) -> InputAction {
    // Invariant (checked by the tripwire): top() == Effort ⇒ effort is Some.
    let Some(state) = &mut app.effort else {
        return InputAction::None;
    };
    if let Event::Key(key) = event {
        return match super::effort::handle_event(state, key) {
            super::effort::InputOutcome::Close => {
                app.effort = None;
                app.modal_stack.pop();
                InputAction::None
            }
            super::effort::InputOutcome::Apply(level) => {
                app.effort = None;
                app.modal_stack.pop();
                InputAction::EffortApply(level)
            }
            super::effort::InputOutcome::None => InputAction::None,
        };
    }
    InputAction::None
}

/// Stack-routed pane handler for the `/sessions` modal. `Close` drops the
/// state, pops the stack and stops the poller ([`super::sessions::close`]);
/// `Op` defers the daemon request to the async loop.
fn route_sessions(event: Event, app: &mut App) -> InputAction {
    // Invariant (checked by the tripwire): top() == Sessions ⇒ sessions is Some.
    let Some(state) = &mut app.sessions else {
        return InputAction::None;
    };
    if let Event::Key(key) = event {
        return match super::sessions::handle_event(state, key) {
            super::sessions::InputOutcome::Close => {
                super::sessions::close(app);
                InputAction::None
            }
            super::sessions::InputOutcome::Op(op) => InputAction::SessionsOp(op),
            super::sessions::InputOutcome::Past(cmd) => InputAction::SessionsPast(cmd),
            super::sessions::InputOutcome::Copy(text) => InputAction::CopyText(text),
            super::sessions::InputOutcome::None => InputAction::None,
        };
    }
    InputAction::None
}

/// P7.5 stack-routed pane handler for the `/model` · `/models` modal.
///
/// Performs exactly what the deleted legacy chain arm did (byte-identical
/// dispatch to `models::handle_event`), and additionally POPS the modal stack
/// on the two close paths — keeping `modal_stack.contains(Models)` in sync
/// with `app.models.is_some()` (asserted by `debug_assert_stack_sync`).
///
/// Outcome translation (§7 P7.5): `Close` → `PaneOutcome::Pop` (clear the
/// field and pop, return `None`); `Apply` → `PaneOutcome::PopThen(ModelsApply)`
/// (clear the field and pop, then defer the apply to the async loop);
/// `ExpandProvider` → `PaneOutcome::Action(ModelsExpandProvider)` (defer only,
/// modal stays open, no pop); `None` → `Consumed`. Models never coexists with
/// another modal (§6), so the `InputAction` is returned directly — the
/// `PaneOutcome` mapping above is realized inline, matching the P7.4
/// `route_help_find` shape.
fn route_models(
    event: Event,
    app: &mut App,
    runtime: &impl agent_engine::session::RuntimeRead,
) -> InputAction {
    // Invariant (checked by the tripwire): top() == Models ⇒ models is Some.
    let Some(state) = &mut app.models else {
        return InputAction::None;
    };
    if let Event::Key(key) = event {
        return match super::models::handle_event(state, key, runtime.model()) {
            super::models::InputOutcome::Close => {
                app.models = None;
                app.modal_stack.pop();
                InputAction::None
            }
            super::models::InputOutcome::Apply(model) => {
                app.models = None;
                app.modal_stack.pop();
                InputAction::ModelsApply(model)
            }
            super::models::InputOutcome::None => InputAction::None,
            super::models::InputOutcome::Trusted(model) => {
                // Explicit user trust action: extend the live delegation policy
                // so subagent dispatch honors the grant this session. The
                // config favorite is already persisted; a policy refusal (e.g.
                // malformed ID) must not break the picker interaction.
                InputAction::GrantWorkerModel(model)
            }
            super::models::InputOutcome::ExpandProvider(provider) => {
                InputAction::ModelsExpandProvider(provider)
            }
        };
    }
    InputAction::None
}

/// P7.6 stack-routed pane handler for the `/plugins` marketplace modal.
///
/// Performs exactly what the deleted legacy chain arm did (byte-identical
/// dispatch to `plugins::handle_event`), and additionally POPS the modal stack
/// on the sole close path — keeping `modal_stack.contains(Plugins)` in sync
/// with `app.plugins.is_some()` (asserted by `debug_assert_stack_sync`).
///
/// Outcome translation (§7 P7.6): `Close` → `PaneOutcome::Pop` (clear the field
/// and pop, return `None`); `None` → `Consumed`; every OTHER `InputOutcome`
/// (AddMarketplace, InstallRequested, Uninstall, …) → `PaneOutcome::Action`,
/// i.e. deferred to the async loop verbatim via `InputAction::PluginsOutcome`,
/// leaving the modal open (no pop). The `PaneOutcome` mapping is realized
/// inline, matching the P7.4/P7.5 `route_help_find` / `route_models` shape.
///
/// Depth subtlety (post-P7.7): when plugins is opened from an already-open
/// settings modal (marketplace-from-settings), settings is ITSELF a stack
/// member — so the stack is a real two-deep `[Settings, Plugins]`, with Plugins
/// on top. This `Close` path pops Plugins (`app.plugins = None` + pop) back to
/// `[Settings]`, and `route_settings` resumes routing the still-open settings
/// modal. The chain no longer exists; the fall-back is the stack level below.
fn route_plugins(event: Event, app: &mut App) -> InputAction {
    // Invariant (checked by the tripwire): top() == Plugins ⇒ plugins is Some.
    let Some(state) = &mut app.plugins else {
        return InputAction::None;
    };
    if let Event::Key(key) = event {
        return match super::plugins::handle_event(state, key) {
            super::plugins::InputOutcome::Close => {
                app.plugins = None;
                app.modal_stack.pop();
                InputAction::None
            }
            super::plugins::InputOutcome::None => InputAction::None,
            other => InputAction::PluginsOutcome(other),
        };
    }
    InputAction::None
}

/// P7.7 stack-routed pane handler for the `/settings` modal AND its nested
/// `PaneId::PluginEditor` (the `ActiveEditor::PluginCustom` editor promoted to
/// a real second stack level). BOTH `PaneId::Settings` and `PaneId::PluginEditor`
/// dispatch here: when a PluginCustom editor is active it is `top()` and this
/// handler's first block forwards keys to it (Esc pops PluginEditor); otherwise
/// Settings is `top()` and the normal settings handling runs.
///
/// The 12 `InputOutcome` match arms — INCLUDING the synchronous config-file
/// writes (`write_plugin_config`, `write_config_value`, `toggle_plugin_config`)
/// and the theme preview/revert side-effects — are moved VERBATIM from the
/// deleted legacy chain arm. They execute at exactly the same point, in the same
/// order, as before: nothing is reordered, deferred, or hoisted. The ONLY
/// additions are the two `app.modal_stack.pop()` calls that mirror the two
/// `= None` close assignments (`app.settings = None` on `Close`; `edit_mode =
/// None` on the PluginCustom Esc) — keeping the stack in sync with the fields
/// (asserted by `debug_assert_stack_sync`). `app.modal_stack` is a field
/// disjoint from `app.settings`, so the pops borrow-check beside the live
/// `state` borrow exactly as the existing `app.model_health.clone()` does.
fn route_settings(
    event: Event,
    app: &mut App,
    runtime: &impl agent_engine::session::RuntimeRead,
    registry: &Arc<CommandRegistry>,
) -> InputAction {
    // Invariant (checked by the tripwire): top() == Settings | PluginEditor ⇒
    // settings is Some.
    if let Some(state) = &mut app.settings {
        if let Some(super::settings::ActiveEditor::PluginCustom {
            plugin_id,
            category,
            field,
            ..
        }) = &state.edit_mode
        {
            if let Event::Key(key) = event {
                if key.code == KeyCode::Esc {
                    // P7.7: Esc on the nested PluginCustom editor POPS
                    // PaneId::PluginEditor — clears edit_mode while Settings stays
                    // open, byte-identical to the pre-migration chain behaviour.
                    state.edit_mode = None;
                    app.modal_stack.pop();
                    return InputAction::None;
                }
                return InputAction::PluginEditorKey {
                    plugin_id: plugin_id.clone(),
                    category: category.clone(),
                    field: field.clone(),
                    key,
                };
            }
            return InputAction::None;
        }
        // Handle paste into active editors (API key, text, custom model)
        if let Event::Paste(text) = event {
            match &mut state.edit_mode {
                Some(super::settings::ActiveEditor::ApiKey { buffer, .. }) => {
                    buffer.push_str(&text);
                }
                Some(super::settings::ActiveEditor::Text { buffer, .. }) => {
                    buffer.push_str(&text);
                }
                Some(super::settings::ActiveEditor::CustomModel { buffer, .. }) => {
                    buffer.push_str(&text);
                }
                _ => {}
            }
            return InputAction::None;
        }
        if let Event::Key(key) = event {
            let mut snap = super::settings::RuntimeSnapshot::from_runtime_with_health(
                runtime,
                registry,
                app.model_health.clone(),
            );
            snap.catalog_overrides = app.catalog_overrides.clone();
            let outcome = super::settings::handle_event(state, key, &snap);
            if app.streaming {
                if let Some(refusal) = super::settings::mid_turn_refusal(&outcome) {
                    state.row_error = Some(refusal);
                    return InputAction::None;
                }
            }
            match outcome {
                super::settings::InputOutcome::Close => {
                    app.settings = None;
                    app.modal_stack.pop();
                }
                super::settings::InputOutcome::None => {}
                super::settings::InputOutcome::Apply { key, value } => {
                    return InputAction::SettingsApply(key, value);
                }
                super::settings::InputOutcome::PluginApply {
                    plugin_id,
                    key,
                    value,
                } => {
                    let row_key = format!("plugin.{}.{}", plugin_id, key);
                    match synaps_cli::extensions::config_store::write_plugin_config(
                        &plugin_id, &key, &value,
                    ) {
                        Ok(()) => {
                            state.edit_mode = None;
                            state.row_error = Some((row_key, "saved".to_string()));
                        }
                        Err(e) => {
                            state.row_error = Some((row_key, e.to_string()));
                        }
                    }
                }
                super::settings::InputOutcome::PluginCustomOpen {
                    plugin_id,
                    category,
                    key,
                } => {
                    return InputAction::PluginEditorOpen {
                        plugin_id,
                        category,
                        field: key,
                    };
                }
                super::settings::InputOutcome::SetProviderKey { provider_id, value } => {
                    // `local.url` is non-secret endpoint configuration and
                    // stays in the config file. Actual API keys are
                    // broker-owned: persist them into the broker credential
                    // store instead of plaintext config.
                    let result = if provider_id == "local.url" {
                        synaps_cli::config::write_config_value(
                            &format!("provider.{}", provider_id),
                            &value,
                        )
                        .map_err(|e| e.to_string())
                    } else {
                        synaps_cli::auth::save_static_key(&provider_id, &value)
                    };
                    let row_key = format!("provider.{}", provider_id);
                    match result {
                        Ok(()) => {
                            state.edit_mode = None;
                            state.row_error = Some((row_key, "saved".to_string()));
                        }
                        Err(e) => {
                            state.row_error = Some((row_key, e));
                        }
                    }
                }
                super::settings::InputOutcome::TogglePlugin { name, enabled } => {
                    let mut config = synaps_cli::config::load_config();
                    match super::plugins::actions::toggle_plugin_config(
                        &name,
                        enabled,
                        &mut config,
                        registry,
                    ) {
                        Ok(()) => {
                            state.row_error = None;
                        }
                        Err(e) => {
                            state.row_error = Some(("disabled_plugins".to_string(), e));
                        }
                    }
                }
                super::settings::InputOutcome::PreviewTheme { name } => {
                    // Animated preview; arrow-key browsing retargets the
                    // in-flight fade from its current frame (no jumps).
                    // Browsing onto "myx" shows the cached live palette
                    // when the subscriber is healthy, not the stale static
                    // snapshot. Previews are transient: they never persist
                    // and never touch the subscriber lifecycle.
                    if let Some(theme) = app.resolve_apply_theme(&name) {
                        super::theme::transition::apply_animated(
                            &mut app.theme_transition,
                            theme,
                            None,
                            std::time::Instant::now(),
                        );
                    }
                }
                super::settings::InputOutcome::RevertTheme => {
                    // Esc-revert: config is untouched, so the subscriber
                    // needs no reconcile. When reverting onto a live myx
                    // (subscriber running), restore the last-good live
                    // palette — the static config load would strand the
                    // screen on the snapshot until the next track change.
                    let theme = app
                        .myx_last_live
                        .clone()
                        .filter(|_| app.myx_task.is_some())
                        .unwrap_or_else(super::theme::load_theme_from_config);
                    super::theme::transition::apply_animated(
                        &mut app.theme_transition,
                        theme,
                        None,
                        std::time::Instant::now(),
                    );
                }
                super::settings::InputOutcome::OpenPluginsMarketplace => {
                    return InputAction::OpenPluginsMarketplace;
                }
                super::settings::InputOutcome::PingModels => {
                    return InputAction::PingModels;
                }
            }
        }
        // Swallow all other events while settings is open.
        return InputAction::None;
    }
    InputAction::None
}

/// P7.8: reconcile the SecretPrompt pane against the async queue (§5).
///
/// The secret-prompt queue is NOT user-opened: tools deep in the engine send
/// requests over an mpsc channel, and `submit()` / `cancel()` auto-activate the
/// next queued prompt — so activation and deactivation both happen OUTSIDE any
/// input event. Rather than couple push/pop to a keypress, this reconciles the
/// stack to the queue's `is_active()`: push when active but absent, remove when
/// inactive but present. Called (a) after `poll_requests` in the tick arm
/// (`mod.rs`), and (b) after every `submit()` / `cancel()` in the pane handler.
/// Queue chaining is handled for free — the pane stays on the stack while
/// `is_active()` remains true across consecutive prompts.
pub(super) fn reconcile_secret_prompt(app: &mut App) {
    let active = app.secret_prompts.is_active();
    let on_stack = app.modal_stack.contains(super::focus::PaneId::SecretPrompt);
    match (active, on_stack) {
        (true, false) => app.modal_stack.push(super::focus::PaneId::SecretPrompt),
        (false, true) => app.modal_stack.remove(super::focus::PaneId::SecretPrompt),
        _ => {}
    }
}

/// P7.8 stack-routed pane handler for the async secret / masked-input prompt
/// and (by `PromptKind`) the y/n confirm dialog.
///
/// Secret reproduces the former inline `mod.rs` interception VERBATIM: Enter submits,
/// Esc cancels, Backspace deletes, Char / per-char Paste append, everything
/// else is swallowed (`PaneOutcome::Consumed`). After `submit()` / `cancel()`
/// (which may auto-activate the next queued prompt) it reconciles the stack so
/// the pane stays while another prompt is pending and pops when the queue
/// drains. Returns `InputAction::None`; the former inline `app.request_redraw()`
/// is preserved by `request_immediate_redraw` on the input path (`mod.rs`).
fn route_secret_prompt(event: Event, app: &mut App) -> InputAction {
    use synaps_cli::tools::PromptKind;
    let is_confirm = app
        .secret_prompts
        .active()
        .is_some_and(|p| p.kind == PromptKind::Confirm);
    if is_confirm {
        // Confirm dialog: a button lightbox, no free-text field.
        //   (guard)              → every key/paste is ignored until there has
        //                          been 400 ms with no input: each ignored key
        //                          restarts the guard, so typing that runs on
        //                          past the dialog opening never answers it.
        //                          Held-key repeats are always ignored.
        //   y / Y                → Allow (answers "y")
        //   n / N                → Deny  (answers None)
        //   Esc                  → Deny, or cancel a pending "Allow all"
        //   ← → Tab BackTab      → move focus (no wrap-around)
        //   Enter                → activate the FOCUSED button; Deny is the
        //                          default focus, so a bare Enter denies.
        //                          On "Allow all" the first Enter only asks
        //                          "Press Enter again…" (fresh 400 ms guard);
        //                          the second Enter arms it.
        // "Allow all" has no letter key. Everything else — including pastes
        // — is swallowed so nothing can form an allow.
        use synaps_cli::tools::ConfirmChoice;
        let repeat = matches!(&event, Event::Key(k) if k.kind == crossterm::event::KeyEventKind::Repeat);
        let typed = matches!(&event, Event::Key(_) | Event::Paste(_));
        // Any typed event other than Enter/Esc cancels a pending "Allow
        // all" — even when the guard swallows it (prA I-R4-4: keys typed
        // right after the first Enter land inside its fresh guard).
        let enter_or_esc = matches!(
            &event,
            Event::Key(k) if matches!(k.code, KeyCode::Enter | KeyCode::Esc)
        );
        if typed && !enter_or_esc {
            app.secret_prompts.cancel_allow_all_pending();
        }
        if repeat || !app.secret_prompts.input_armed() {
            // Only typing restarts the guard; mouse motion, resize or focus
            // events must not keep the dialog dead.
            if typed {
                app.secret_prompts.restart_input_guard();
            }
            return InputAction::None;
        }
        if let Event::Key(key) = event {
            let answered = match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    app.secret_prompts.confirm_answer(ConfirmChoice::Allow)
                }
                KeyCode::Esc if app.secret_prompts.cancel_allow_all_pending() => None,
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    app.secret_prompts.confirm_answer(ConfirmChoice::Deny)
                }
                KeyCode::Enter => app.secret_prompts.confirm_activate_focused(),
                KeyCode::Right | KeyCode::Tab => {
                    app.secret_prompts.move_confirm_focus(true);
                    None
                }
                KeyCode::Left | KeyCode::BackTab => {
                    app.secret_prompts.move_confirm_focus(false);
                    None
                }
                _ => None,
            };
            // Arming "Allow all" is announced by the session actor as a
            // SystemNotice to every attached client (this one included), so
            // nothing is printed locally.
            if answered.is_some() {
                reconcile_secret_prompt(app);
            }
        }
        return InputAction::None;
    }
    match event {
        Event::Key(key) => match key.code {
            KeyCode::Enter => {
                app.secret_prompts.submit();
                reconcile_secret_prompt(app);
            }
            KeyCode::Esc => {
                app.secret_prompts.cancel();
                reconcile_secret_prompt(app);
            }
            KeyCode::Backspace => app.secret_prompts.backspace(),
            KeyCode::Char(c) => app.secret_prompts.push_char(c),
            _ => {}
        },
        Event::Paste(text) => {
            for ch in text.chars() {
                app.secret_prompts.push_char(ch);
            }
        }
        _ => {}
    }
    InputAction::None
}

fn open_help_find_for_ambiguous_slash(app: &mut App, registry: &Arc<CommandRegistry>) -> bool {
    let Some(query) = synaps_cli::help::prefilter_query_for_slash_command(app.input_first_line())
    else {
        return false;
    };
    let help_registry = synaps_cli::help::HelpRegistry::new(
        synaps_cli::help::builtin_entries(),
        registry.plugin_help_entries(),
    );
    if help_registry.command_prefix_match_count(&query) < 2 {
        return false;
    }
    app.help_find = Some(synaps_cli::help::HelpFindState::new(
        help_registry.entries().to_vec(),
        &query,
    ));
    // P7.4: mirror the `= Some(..)` open with a stack push (§6: push accompanies
    // every open of a migrated modal). help_find never coexists, so this is a
    // depth 0 → 1 push.
    app.modal_stack.push(super::focus::PaneId::HelpFind);
    true
}

/// Byte length of the longest prefix shared by all `matches` (non-empty),
/// always ending on a char boundary of the first one.
fn common_prefix_len(matches: &[String]) -> usize {
    let first = &matches[0];
    let mut common_len = (0..first.len())
        .take_while(|&i| {
            matches
                .iter()
                .all(|m| m.as_bytes().get(i) == first.as_bytes().get(i))
        })
        .count();
    while !first.is_char_boundary(common_len) {
        common_len -= 1;
    }
    common_len
}

/// Tab completion for slash commands. First Tab completes to the longest
/// common prefix; subsequent Tabs cycle through all matches. Falls back to
/// fuzzy matching when no prefix matches exist. Cycle state is cleared by
/// any non-Tab keypress (see input handler).
fn handle_tab_complete(app: &mut App, registry: &Arc<CommandRegistry>) {
    let commands = super::commands::all_commands_with_skills(registry);

    // If already cycling, advance to the next match.
    if let Some((ref prefix, idx, ref matching_cmds)) = app.tab_cycle.clone() {
        if matching_cmds.is_empty() {
            app.tab_cycle = None;
            return;
        }
        let next = (idx + 1) % matching_cmds.len();
        app.set_input_text(&format!("/{}", matching_cmds[next]));
        app.tab_cycle = Some((prefix.clone(), next, matching_cmds.clone()));
        return;
    }

    // Fresh tab press — find matches for the current partial.
    let partial = app.input_first_line()[1..].to_string();
    let matches: Vec<String> = commands
        .iter()
        .filter(|c| c.starts_with(partial.as_str()))
        .cloned()
        .collect();

    if matches.len() == 1 {
        app.set_input_text(&format!("/{}", matches[0]));
        return;
    }

    if !matches.is_empty() {
        // Multiple prefix matches: first extend to longest common prefix; if that
        // didn't add anything new, start cycling through matches.
        let first = &matches[0];
        let common_len = common_prefix_len(&matches);

        if common_len > partial.len() {
            // Extend to common prefix — don't start cycling yet.
            app.set_input_text(&format!("/{}", &first[..common_len]));
        } else {
            // Already at common prefix — start cycle from match[0].
            app.set_input_text(&format!("/{}", matches[0]));
            app.tab_cycle = Some((partial, 0, matches));
        }
        return;
    }

    // No prefix matches — try fuzzy matching
    if let Some(fuzzy) = super::commands::fuzzy_match(&partial, &commands) {
        app.set_input_text(&format!("/{}", fuzzy));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
    use synaps_cli::Session;

    #[test]
    fn common_prefix_len_stops_on_char_boundary() {
        let m = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // "é" = C3 A9, "è" = C3 A8: they share a byte, not a character.
        assert_eq!(common_prefix_len(&m(&["éa", "èb"])), 0);
        assert_eq!(common_prefix_len(&m(&["aéa", "aèb"])), 1);
        assert_eq!(common_prefix_len(&m(&["abc", "abd"])), 2);
        assert_eq!(common_prefix_len(&m(&["é"])), 2);
    }

    #[test]
    fn tab_complete_does_not_panic_when_matches_split_a_character() {
        // "é" = C3 A9, "è" = C3 A8: "/x" + Tab used to slice inside the char.
        let registry = Arc::new(CommandRegistry::new(&["xéa", "xèb"], vec![]));
        let mut app = make_app();
        app.set_input_text("/x");
        handle_tab_complete(&mut app, &registry);
        // No longer prefix to add, so it starts cycling from the first match.
        assert_eq!(app.input_first_line(), "/xèb");
        assert!(app.tab_cycle.is_some());
    }

    fn models_key(code: KeyCode) -> Event {
        Event::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn routed_models_search_navigation_applies_visible_provider_qualified_id() {
        use crate::tui::focus::PaneId;
        use crate::tui::models::{
            ExpandedLoadState, ExpandedModelEntry, ExpandedModelsState, ModelsModalState,
        };
        let runtime = synaps_cli::Runtime::new_headless();
        let mut app = make_app();
        let mut models = ModelsModalState::new();
        models.expanded = Some(ExpandedModelsState {
            provider_key: "github-copilot".into(),
            provider_name: "GitHub Copilot".into(),
            cursor: 0,
            search: String::new(),
            load_state: ExpandedLoadState::Ready(vec![
                ExpandedModelEntry::new(
                    "github-copilot/claude-opus-4.7".into(),
                    "Opus 4.7".into(),
                    false,
                ),
                ExpandedModelEntry::new(
                    "github-copilot/claude-opus-4.8".into(),
                    "Opus 4.8".into(),
                    false,
                ),
            ]),
        });
        app.models = Some(models);
        app.modal_stack.push(PaneId::Models);
        for ch in "opus 4".chars() {
            assert!(matches!(
                route_models(models_key(KeyCode::Char(ch)), &mut app, &runtime),
                InputAction::None
            ));
        }
        assert!(matches!(
            route_models(models_key(KeyCode::Down), &mut app, &runtime),
            InputAction::None
        ));
        match route_models(models_key(KeyCode::Enter), &mut app, &runtime) {
            InputAction::ModelsApply(id) => assert_eq!(id, "github-copilot/claude-opus-4.8"),
            _ => panic!("Enter did not apply selected visible model"),
        }
        assert!(app.models.is_none());
        assert_eq!(app.modal_stack.top(), PaneId::Chat);
    }

    /// Windows consoles and kitty-protocol terminals emit a Release event for
    /// every key press. `handle_event` must drop Release events for ALL panes
    /// (the chat textarea tolerates them, but modal pane handlers would act
    /// twice — the "double-tap" navigation bug on Windows).
    #[test]
    fn key_release_events_are_dropped_in_models_pane() {
        use crate::tui::focus::PaneId;
        use crate::tui::models::ModelsModalState;
        let runtime = synaps_cli::Runtime::new_headless();
        let mut app = make_app();
        app.models = Some(ModelsModalState::new());
        app.modal_stack.push(PaneId::Models);
        let keybinds = synaps_cli::skills::keybinds::KeybindRegistry::default();
        let registry = Arc::new(CommandRegistry::new(&[], vec![]));
        let release = Event::Key(crossterm::event::KeyEvent {
            code: KeyCode::Down,
            modifiers: KeyModifiers::NONE,
            kind: crossterm::event::KeyEventKind::Release,
            state: crossterm::event::KeyEventState::empty(),
        });
        assert!(matches!(
            handle_event(release, &mut app, &runtime, false, &registry, &keybinds, 3),
            InputAction::None
        ));
    }

    /// A lone `Char` Release is an Alt-code character on Windows (a paste of
    /// `—` arrived as nothing); elsewhere a Release is still dropped.
    #[test]
    fn a_lone_character_release_types_on_windows_only() {
        let runtime = synaps_cli::Runtime::new_headless();
        let mut app = make_app();
        let keybinds = synaps_cli::skills::keybinds::KeybindRegistry::default();
        let registry = Arc::new(CommandRegistry::new(&[], vec![]));
        let key = |c, kind| {
            Event::Key(crossterm::event::KeyEvent {
                code: KeyCode::Char(c),
                modifiers: KeyModifiers::NONE,
                kind,
                state: crossterm::event::KeyEventState::empty(),
            })
        };
        use crossterm::event::KeyEventKind::{Press, Release};
        for ev in [key('a', Press), key('a', Release), key('—', Release), key('b', Press), key('b', Release)] {
            handle_event(ev, &mut app, &runtime, false, &registry, &keybinds, 3);
        }
        assert_eq!(app.input_text(), if cfg!(windows) { "a—b" } else { "ab" });
    }

    /// AltGr types `@` on a German layout; Windows reports it as Ctrl+Alt+@.
    #[test]
    fn an_altgr_character_is_typed_on_windows() {
        let runtime = synaps_cli::Runtime::new_headless();
        let mut app = make_app();
        let keybinds = synaps_cli::skills::keybinds::KeybindRegistry::default();
        let registry = Arc::new(CommandRegistry::new(&[], vec![]));
        let at = Event::Key(crossterm::event::KeyEvent {
            code: KeyCode::Char('@'),
            modifiers: KeyModifiers::CONTROL | KeyModifiers::ALT,
            kind: crossterm::event::KeyEventKind::Press,
            state: crossterm::event::KeyEventState::empty(),
        });
        handle_event(at, &mut app, &runtime, false, &registry, &keybinds, 3);
        assert_eq!(app.input_text(), if cfg!(windows) { "@" } else { "" });
    }

    fn make_app() -> App {
        App::new(Session::new("test-model", "low", None))
    }

    fn scroll_event(kind: MouseEventKind) -> crossterm::event::MouseEvent {
        MouseEvent {
            kind,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// When scroll_lines=5 is configured, one ScrollUp event must add exactly 5
    /// to scroll_back (not the hardcoded 3).
    #[test]
    fn scroll_up_uses_configured_step() {
        let mut app = make_app();
        app.transcript.test_set_scroll_back(0);
        handle_mouse(scroll_event(MouseEventKind::ScrollUp), &mut app, 5);
        assert_eq!(
            app.transcript.scroll_back_pos(),
            5,
            "scroll_back should be 5 with scroll_lines=5"
        );
    }

    /// When scroll_lines=5 is configured, one ScrollDown event must subtract 5
    /// (clamped to 0) from scroll_back.
    #[test]
    fn scroll_down_uses_configured_step() {
        let mut app = make_app();
        app.transcript.test_set_scroll_back(10);
        handle_mouse(scroll_event(MouseEventKind::ScrollDown), &mut app, 5);
        assert_eq!(
            app.transcript.scroll_back_pos(),
            5,
            "scroll_back should decrease by 5"
        );
    }

    /// When scroll_lines is absent (None) the caller passes the default of 3.
    /// Verify the default of 3 is what the caller should use.
    #[test]
    fn scroll_default_step_is_3() {
        let cfg = synaps_cli::config::SynapsConfig::default();
        let step = cfg.scroll_lines.unwrap_or(3);
        assert_eq!(step, 3, "default scroll step must be 3 when unconfigured");
    }

    /// Configured value is read through SynapsConfig::scroll_lines.
    #[test]
    fn scroll_configured_step_is_used_via_config() {
        let cfg = synaps_cli::config::SynapsConfig {
            scroll_lines: Some(7),
            ..Default::default()
        };
        let step = cfg.scroll_lines.unwrap_or(3);
        assert_eq!(step, 7);
    }

    // ── P2: editing keys route through the TextArea editor ────────────────

    /// Drive one keypress through the chat-pane key handler (not streaming).
    fn press(app: &mut App, code: KeyCode, mods: KeyModifiers) -> InputAction {
        let registry = Arc::new(CommandRegistry::new(&[], vec![]));
        let keybinds = synaps_cli::skills::keybinds::KeybindRegistry::new();
        handle_key(
            crossterm::event::KeyEvent::new(code, mods),
            app,
            false,
            &registry,
            &keybinds,
        )
    }

    /// Shift-Enter inserts a newline into the buffer instead of submitting.
    /// A plugin keybind that injects `prompt`, pressed with Ctrl-Shift-P.
    fn press_inject(app: &mut App, prompt: &str) -> InputAction {
        let registry = Arc::new(CommandRegistry::new(&[], vec![]));
        let mut keybinds = synaps_cli::skills::keybinds::KeybindRegistry::new();
        keybinds.register_plugin(
            "p",
            &[synaps_cli::skills::keybinds::ManifestKeybind {
                key: "C-S-p".into(),
                action: "inject_prompt".into(),
                command: None,
                skill: None,
                prompt: Some(prompt.into()),
                script: None,
                description: None,
            }],
            std::path::Path::new("/tmp"),
        );
        let mods = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
        handle_key(crossterm::event::KeyEvent::new(KeyCode::Char('p'), mods), app, false, &registry, &keybinds)
    }

    /// prG R2: plugin keybinds are checked before the worker-view handling,
    /// so an inject-prompt bind pressed in a worker view submitted to MAIN.
    /// It steers the watched worker instead, or is refused in its view.
    #[test]
    fn an_inject_prompt_keybind_in_a_worker_view_never_submits_to_main() {
        let mut app = make_app();
        assert!(
            matches!(press_inject(&mut app, "run the tests"), InputAction::Submit(t) if t == "run the tests"),
            "on main it submits, as before"
        );
        let clock = app.clock.clone();
        let w = app.threads.open_worker("sa_1", 1, "scout", clock, (0, 0));
        w.status = "running".into();
        w.steerable = true;
        app.threads.focus_worker("sa_1");
        assert!(matches!(
            press_inject(&mut app, "run the tests"),
            InputAction::SubagentSteer { handle_id, text } if handle_id == "sa_1" && text == "run the tests"
        ));
        let w = app.threads.worker_mut("sa_1").unwrap();
        w.status = "completed".into();
        w.steerable = false;
        assert!(matches!(press_inject(&mut app, "run the tests"), InputAction::None));
        let note = app.threads.worker("sa_1").unwrap().store.messages().last().map(|m| match &m.msg {
            ChatMessage::System(t) => t.clone(),
            _ => String::new(),
        });
        assert!(note.unwrap_or_default().contains("read-only"), "refused in the view");
    }

    /// Idle, `//text` submits `/text` and an unknown `/name` stays a
    /// command; in a worker view `//text` steers the worker with `/text`.
    #[test]
    fn a_double_slash_line_is_text_starting_with_slash() {
        let mut app = make_app();
        app.set_input_text("//etc/hosts is wrong");
        assert!(matches!(
            press(&mut app, KeyCode::Enter, KeyModifiers::NONE),
            InputAction::Submit(t) if t == "/etc/hosts is wrong"
        ));
        app.set_input_text("/nosuch secret-value");
        assert!(matches!(
            press(&mut app, KeyCode::Enter, KeyModifiers::NONE),
            InputAction::SlashCommand(c, a) if c == "nosuch" && a == "secret-value"
        ));
        let clock = app.clock.clone();
        let w = app.threads.open_worker("sa_1", 1, "scout", clock, (0, 0));
        w.status = "running".into();
        w.steerable = true;
        app.threads.focus_worker("sa_1");
        app.set_input_text("//x");
        assert!(matches!(
            press(&mut app, KeyCode::Enter, KeyModifiers::NONE),
            InputAction::SubagentSteer { handle_id, text } if handle_id == "sa_1" && text == "/x"
        ));
    }

    /// 04-tui I1: in a worker view, Enter on an empty box with staged
    /// attachments fell through to the attachment-only submit, to MAIN.
    #[test]
    fn enter_with_only_attachments_in_a_worker_view_sends_nothing_to_main() {
        let mut app = make_app();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, "hi").unwrap();
        let file = agent_engine::attachments::load_attachment_sync(&path).unwrap();
        app.pending_attachments.add(file).unwrap();
        let clock = app.clock.clone();
        app.threads.open_worker("sa_1", 1, "scout", clock, (0, 0));
        app.threads.focus_worker("sa_1");
        assert!(matches!(
            press(&mut app, KeyCode::Enter, KeyModifiers::NONE),
            InputAction::None
        ));
        assert_eq!(app.pending_attachments.len(), 1, "still staged for main");
    }

    #[test]
    fn shift_enter_inserts_newline() {
        let mut app = make_app();
        press(&mut app, KeyCode::Char('a'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('b'), KeyModifiers::NONE);
        assert!(matches!(
            press(&mut app, KeyCode::Enter, KeyModifiers::SHIFT),
            InputAction::None
        ));
        press(&mut app, KeyCode::Char('c'), KeyModifiers::NONE);
        assert_eq!(app.input_text(), "ab\nc");
        assert_eq!(app.cursor_char_pos(), 4);
    }

    /// Up inside a multi-line buffer moves the cursor, not history (§3.3).
    #[test]
    fn up_on_multiline_buffer_moves_cursor_not_history() {
        let mut app = make_app();
        app.input_history.push("older entry".to_string());
        app.set_input_text("line1\nline2"); // cursor at end: row 1
        press(&mut app, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(app.input_text(), "line1\nline2", "buffer must be untouched");
        assert_eq!(app.history_index, None, "history must not engage");
        assert_eq!(app.editor.cursor().0, 0, "cursor should move to row 0");
        // A second Up — now on the first line — engages history.
        press(&mut app, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(app.input_text(), "older entry");
        assert_eq!(app.history_index, Some(0));
    }

    /// Up on a single-line buffer recalls history immediately, and Down at
    /// the last line restores the stashed draft.
    #[test]
    fn up_on_single_line_triggers_history() {
        let mut app = make_app();
        app.input_history.push("older entry".to_string());
        app.set_input_text("draft");
        press(&mut app, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(app.input_text(), "older entry");
        assert_eq!(app.history_index, Some(0));
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(app.input_text(), "draft", "Down at edge restores stash");
        assert_eq!(app.history_index, None);
    }

    /// Ctrl-U clears the WHOLE buffer (our semantics, not the lib default).
    #[test]
    fn ctrl_u_clears_whole_buffer() {
        let mut app = make_app();
        app.set_input_text("hello\nworld");
        press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert!(app.input_is_empty());
        assert_eq!(app.cursor_char_pos(), 0);
    }

    /// E-P8 T2: Ctrl-C while the driver is armed → Abort (→ Cancel), NOT Quit.
    #[test]
    fn ctrl_c_while_driver_armed_aborts_not_quits() {
        let mut app = make_app();
        // Not armed → Ctrl-C quits.
        assert!(matches!(
            press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL),
            InputAction::Quit
        ));
        app.driver_ui.armed = true;
        // Armed → Ctrl-C stops the driver (Abort → SessionCommand::Cancel).
        assert!(matches!(
            press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL),
            InputAction::Abort
        ));
    }

    /// E-P8 T2: Esc while armed (even when NOT streaming) → Abort (→ Cancel).
    #[test]
    fn esc_while_driver_armed_aborts_even_when_idle() {
        let mut app = make_app();
        // Not armed, not streaming → Esc is a no-op.
        assert!(matches!(
            press(&mut app, KeyCode::Esc, KeyModifiers::NONE),
            InputAction::None
        ));
        app.driver_ui.armed = true;
        assert!(matches!(
            press(&mut app, KeyCode::Esc, KeyModifiers::NONE),
            InputAction::Abort
        ));
    }

    /// Backspace / word-delete route through the editor.
    #[test]
    fn editing_keys_forward_to_editor() {
        let mut app = make_app();
        for c in "hi there".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }
        press(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(app.input_text(), "hi ther");
        press(&mut app, KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(app.input_text(), "hi ");
        assert_eq!(app.cursor_char_pos(), 3);
    }
}
