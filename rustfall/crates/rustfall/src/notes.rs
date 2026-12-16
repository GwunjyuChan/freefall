//! `rustfall notes`: per-app notes, the instructions the model follows in
//! one app only (`cmd_notes` in cli.py).

use std::process::ExitCode;

use clap::Subcommand;
use rustfall_brain::app_notes::{AppNotes, AppNotesError, MAX_APPS, MAX_CHARS, MAX_LINES, Notes};
use rustfall_brain::decide::structured::py_dumps;
use rustfall_config::{Config, Env};
use serde_json::{Map, Value, json};

#[derive(Subcommand, Clone)]
pub enum NotesCmd {
    /// Show every app's notes (the default).
    List,
    /// Add a note for an app: rustfall notes add Mail "Sign emails with Best, Sam".
    Add { app: String, text: String },
    /// Forget every note for an app.
    Remove { app: String },
    /// Forget all notes for all apps.
    Clear,
}

/// The JSON line Freefall.app shows in Settings when the config is broken.
pub fn config_error_json(e: &dyn std::fmt::Display) -> ExitCode {
    let message =
        format!("The brain's config file has an error, so notes cannot be read or changed until it is fixed: {e}");
    let out = json!({"ok": false, "error": message, "app": null, "apps": {}, "enabled": true});
    println!("{}", py_dumps(&out));
    ExitCode::from(2)
}

fn apps_json(notes: &Notes) -> Value {
    let m: Map<String, Value> = notes.iter().map(|(a, l)| (a.clone(), Value::from(l.clone()))).collect();
    Value::Object(m)
}

pub fn run(cfg: &Config, env: &dyn Env, cmd: Option<NotesCmd>, as_json: bool) -> ExitCode {
    let store = AppNotes::in_data_dir(&cfg.data_path(env));
    let cmd = cmd.unwrap_or(NotesCmd::List);
    if as_json {
        return run_json(cfg, &store, cmd);
    }
    let done: Result<ExitCode, AppNotesError> = (|| {
        match cmd {
            NotesCmd::Add { app, text } => {
                let (app, lines) = store.add(&app, &text)?;
                println!("{app}: {} of {MAX_LINES} notes", lines.len());
            }
            NotesCmd::Remove { app: name } => match store.remove(&name)? {
                Some(app) => println!("removed the notes for {app}"),
                None => {
                    println!("no notes for {}", rustfall_brain::commands::text::py_strip(&name));
                    return Ok(ExitCode::from(1));
                }
            },
            NotesCmd::Clear => {
                store.clear()?;
                println!("removed all app notes");
            }
            NotesCmd::List => {
                let notes = store.all()?;
                if notes.is_empty() {
                    println!("no app notes yet: rustfall notes add <App> \"<note>\"");
                }
                for (app, lines) in &notes {
                    println!("{app}:");
                    for line in lines {
                        println!("  - {line}");
                    }
                }
                println!(
                    "(up to {MAX_APPS} apps, {MAX_LINES} notes each, {MAX_CHARS} characters per note; stored in {})",
                    store.path.display()
                );
                if !cfg.app_notes {
                    println!("note: app_notes is off in the config, so these are not sent to the model");
                }
            }
        }
        Ok(ExitCode::SUCCESS)
    })();
    done.unwrap_or_else(|e| {
        eprintln!("error: {e}");
        ExitCode::from(2)
    })
}

/// One JSON object for Freefall.app (Settings > Privacy): the outcome, the
/// app name the notes are stored under, every app's notes, and whether notes
/// are sent at all. Exit 0 when the action worked. ASCII only.
fn run_json(cfg: &Config, store: &AppNotes, cmd: NotesCmd) -> ExitCode {
    let mut error: Option<String> = None;
    let mut app: Option<String> = None;
    let outcome: Result<(), AppNotesError> = match cmd {
        NotesCmd::Add { app: name, text } => store.add(&name, &text).map(|(a, _)| app = Some(a)),
        NotesCmd::Remove { app: name } => store.remove(&name).map(|a| {
            if a.is_none() {
                error = Some(format!(
                    "no notes for {}",
                    rustfall_brain::commands::text::py_strip(&name)
                ));
            }
            app = a;
        }),
        NotesCmd::Clear => store.clear(),
        NotesCmd::List => Ok(()),
    };
    if let Err(e) = outcome {
        error = Some(e.0);
    }
    // What is stored now, also after a refused change.
    let apps = match store.all() {
        Ok(n) => apps_json(&n),
        Err(e) => {
            error = error.or(Some(e.0));
            json!({})
        }
    };
    let ok = error.is_none();
    let out = json!({"ok": ok, "error": error, "app": app, "apps": apps, "enabled": cfg.app_notes});
    println!("{}", py_dumps(&out));
    if ok { ExitCode::SUCCESS } else { ExitCode::from(1) }
}
