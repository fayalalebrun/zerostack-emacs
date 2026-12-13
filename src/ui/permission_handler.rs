use crossterm::style::Color;
use tokio::sync::mpsc;

use crate::cli::Cli;
use crate::event::UserEvent;
use crate::session::Session;
use crate::ui::renderer::Renderer;
use crate::ui::utils::suggest_pattern;

use super::C_PERM;
use crate::extras::status_signals::StatusSignals;

#[allow(clippy::too_many_arguments)]
pub async fn handle_permission_request(
    ask_req: crate::permission::ask::AskRequest,
    renderer: &mut Renderer,
    session: &mut Session,
    cli: &Cli,
    user_rx: &mut mpsc::Receiver<UserEvent>,
    agent_line_started: &mut bool,
    status_signals: &Option<StatusSignals>,
    was_reasoning: &mut bool,
) -> anyhow::Result<()> {
    // Held from the moment the prompt is on screen until just before the
    // decision returns to the waiting tool, so a listener sees
    // `blocked:permission` then `state:working` around every wait. The guard's
    // Drop covers the `?` early returns below.
    let _blocked = crate::extras::status_signals::blocked_scope(
        status_signals.as_ref(),
        crate::extras::status_signals::BlockedReason::Permission,
    );
    *was_reasoning = false;
    if *agent_line_started {
        renderer.write_line("", Color::White)?;
        *agent_line_started = false;
    }

    // A question uses the same channel as a permission prompt but takes a typed
    // answer, so the model can ask mid-turn instead of ending its turn.
    if ask_req.options.is_some() {
        return ask_question(ask_req, renderer, user_rx).await;
    }

    renderer.write_line(
        &format!("[permission] {}: {}", ask_req.tool, ask_req.input),
        C_PERM,
    )?;
    renderer.write_line(
        "  (y) allow once  (a) allow always  (n) deny  (ESC) abort",
        C_PERM,
    )?;

    renderer.permission_prompt = Some(super::renderer::PermissionPrompt {
        tool: format!("[permission] {}: {}", ask_req.tool, ask_req.input).into(),
        options: "  (y) allow once  (a) allow always  (n) deny  (ESC) abort".into(),
    });
    renderer.render_viewport()?;
    renderer.draw_bottom("", 0, &[], false)?;

    let decision = loop {
        tokio::select! {
            Some(ev) = user_rx.recv() => {
                if let crate::event::UserEvent::Key(key) = ev {
                    match key.code {
                        crossterm::event::KeyCode::Char('y') => break crate::permission::ask::UserDecision::AllowOnce,
                        crossterm::event::KeyCode::Char('a') => {
                            let pattern = suggest_pattern(&ask_req.tool, &ask_req.input);
                            renderer.write_line(
                                &format!("  -> will allow: {}", pattern),
                                Color::Green,
                            )?;
                            break crate::permission::ask::UserDecision::AllowAlways(pattern);
                        }
                        crossterm::event::KeyCode::Char('n') | crossterm::event::KeyCode::Esc => break crate::permission::ask::UserDecision::Deny,
                        _ => {}
                    }
                }
            }
        }
    };

    renderer.permission_prompt = None;

    let allow_pattern = match &decision {
        crate::permission::ask::UserDecision::AllowAlways(p) => Some(p.clone()),
        _ => None,
    };
    let _ = ask_req.reply.send(decision);

    if let Some(pattern) = allow_pattern {
        renderer.write_line(
            &format!("  allowed {} {} (saved to session)", ask_req.tool, pattern),
            Color::Green,
        )?;
        session
            .permission_allowlist
            .push(crate::session::PermissionAllowEntry {
                tool: ask_req.tool.clone(),
                pattern: pattern.into(),
            });
        if !cli.no_session {
            let _ = crate::session::storage::save_session(session);
        }
    }

    Ok(())
}

/// Ask a question and read a typed answer.
///
/// Enter submits, Esc cancels, Backspace edits. The typed text is shown in the
/// prompt line as it is entered, so the user can see what will be sent.
async fn ask_question(
    ask_req: crate::permission::ask::AskRequest,
    renderer: &mut Renderer,
    user_rx: &mut mpsc::Receiver<UserEvent>,
) -> anyhow::Result<()> {
    use crate::permission::ask::UserDecision;
    use crossterm::event::KeyCode;

    let mut prompt = ask_req.input;
    if let Some(options) = ask_req.options.filter(|v| !v.is_empty()) {
        prompt.push_str(&format!(" [options: {}]", options.join(" | ")));
    }
    renderer.write_line(&format!("[question] {}", prompt), C_PERM)?;
    renderer.write_line("  type an answer, Enter to send, ESC to cancel", C_PERM)?;

    let mut typed = String::new();
    let decision = loop {
        renderer.permission_prompt = Some(super::renderer::PermissionPrompt {
            tool: format!("[question] {}", prompt).into(),
            options: format!("  > {typed}").into(),
        });
        renderer.render_viewport()?;
        renderer.draw_bottom("", 0, &[], false)?;
        tokio::select! {
            Some(ev) = user_rx.recv() => {
                if let UserEvent::Key(key) = ev {
                    match key.code {
                        KeyCode::Enter => break UserDecision::Answer(typed.trim().to_string()),
                        KeyCode::Esc => break UserDecision::Deny,
                        KeyCode::Backspace => {
                            typed.pop();
                        }
                        KeyCode::Char(ch) => typed.push(ch),
                        _ => {}
                    }
                }
            }
        }
    };

    renderer.permission_prompt = None;
    match &decision {
        UserDecision::Answer(answer) => {
            renderer.write_line(&format!("  -> {answer}"), Color::Green)?;
        }
        _ => {
            renderer.write_line("  -> cancelled", Color::DarkGrey)?;
        }
    }
    let _ = ask_req.reply.send(decision);
    Ok(())
}
