//! Rules that run a command: Nextcloud's `workflow_script` (decision
//! `nc-flow-scripts.md`).
//!
//! The command comes from an administrator, over the web, and runs with the
//! server's own rights. So the operator has to allow it where only they can:
//! `ENOIKO_NEXTCLOUD_FLOW_SCRIPTS=true` in the server's environment, the
//! counterpart of installing the app. The command does not get to see that
//! environment, which holds the server's secrets.
//!
//! Commands are lines for a shell. The `scratch` image has none, so without
//! one the line is split into words here and its program started directly.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures::TryStreamExt;
use sqlx::PgPool;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::{Notify, Semaphore};
use uuid::Uuid;

use crate::application::ports::file_ports::FileRetrievalUseCase;
use crate::common::di::AppState;

/// How many commands run at once. The others wait their turn.
const PARALLEL: usize = 4;
/// How often to look for commands that another instance has queued.
const TICK: Duration = Duration::from_secs(5);
/// Longer commands are refused.
const MAX_COMMAND: usize = 4096;
/// How much of what a failed command said goes to the log.
const MAX_STDERR: usize = 500;
const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

pub const CREATED: &str = "\\OCP\\Files::postCreate";
pub const WRITTEN: &str = "\\OCP\\Files::postWrite";
pub const RENAMED: &str = "\\OCP\\Files::postRename";
pub const DELETED: &str = "\\OCP\\Files::postDelete";
pub const TOUCHED: &str = "\\OCP\\Files::postTouch";
pub const COPIED: &str = "\\OCP\\Files::postCopy";
pub const TAGGED: &str = "OCP\\SystemTag\\ISystemTagObjectMapper::assignTags";

/// The events a rule can wait for. `TOUCHED` never comes, on Nextcloud
/// either.
pub const EVENTS: [&str; 7] = [CREATED, WRITTEN, RENAMED, DELETED, TOUCHED, COPIED, TAGGED];

static ENABLED: LazyLock<bool> = LazyLock::new(|| {
    std::env::var("ENOIKO_NEXTCLOUD_FLOW_SCRIPTS").is_ok_and(|v| v == "true" || v == "1")
});
static SHELL: LazyLock<Option<PathBuf>> = LazyLock::new(|| {
    let shell =
        std::env::var_os("ENOIKO_NEXTCLOUD_FLOW_SHELL").map_or("/bin/sh".into(), PathBuf::from);
    shell.is_file().then_some(shell)
});
static QUEUED: Notify = Notify::const_new();

/// Whether the operator allows commands at all.
pub fn enabled() -> bool {
    *ENABLED
}

/// What Nextcloud says is wrong with a command and its events.
pub fn check(command: &str, events: &[String]) -> Result<(), String> {
    if command.is_empty() {
        return Err("Please provide a script name".into());
    }
    if command.len() > MAX_COMMAND {
        return Err("The provided operation data is too long".into());
    }
    if events.is_empty() {
        return Err("No events are chosen.".into());
    }
    if let Some(unknown) = events.iter().find(|e| !EVENTS.contains(&e.as_str())) {
        return Err(format!(
            "Entity OCA\\WorkflowEngine\\Entity\\File has no event {unknown}"
        ));
    }
    const NOT_EXECUTABLE: &str = "The script does not seem to be executable";
    if command.trim().is_empty() || command.contains(['\n', '\r', '\0']) {
        return Err(NOT_EXECUTABLE.into());
    }
    if SHELL.is_none() {
        let program = words(command)?.into_iter().next().unwrap_or_default();
        if find(&program).is_none() {
            return Err(NOT_EXECUTABLE.into());
        }
    }
    Ok(())
}

/// Something is in `nc_flow_runs`.
pub(super) fn queued() {
    QUEUED.notify_one();
}

#[derive(Debug, sqlx::FromRow)]
struct Run {
    rule_id: i64,
    command: String,
    event: String,
    object_kind: String,
    object_id: Uuid,
    actor: Option<Uuid>,
    owner: Option<Uuid>,
    path: String,
    /// With a leading `/` complete, else below the owner's files.
    old_path: Option<String>,
}

/// Run what is due, for as long as the server runs.
pub async fn run(state: Arc<AppState>, pool: Arc<PgPool>) {
    if !enabled() {
        return;
    }
    let free = Arc::new(Semaphore::new(PARALLEL));
    loop {
        let Ok(permit) = free.clone().acquire_owned().await else {
            return;
        };
        // Off the queue before it starts: a command that ran halfway when
        // the server stopped is not run a second time, as on Nextcloud.
        let next: sqlx::Result<Option<Run>> = sqlx::query_as(
            "DELETE FROM inplace.nc_flow_runs
              WHERE id = (SELECT id FROM inplace.nc_flow_runs
                           ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED)
             RETURNING rule_id, command, event, object_kind, object_id, actor, owner, path, old_path",
        )
        .fetch_optional(&*pool)
        .await;
        match next {
            Ok(Some(run)) => {
                let (state, pool) = (state.clone(), pool.clone());
                tokio::spawn(async move {
                    let _permit = permit;
                    let (rule, item) = (run.rule_id, run.object_id);
                    match execute(&state, &pool, run).await {
                        Ok(()) => {
                            tracing::debug!(target: "oxicloud::inplace", rule, %item, "command of a rule ran");
                        }
                        Err(e) => {
                            tracing::warn!(target: "oxicloud::inplace", rule, %item, error = %e,
                                "command of a rule failed");
                        }
                    }
                });
                continue;
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(target: "oxicloud::inplace", error = %e, "commands of rules not read");
                tokio::time::sleep(TICK).await;
            }
        }
        drop(permit);
        let _ = tokio::time::timeout(TICK, QUEUED.notified()).await;
    }
}

async fn execute(state: &AppState, pool: &PgPool, run: Run) -> Result<(), String> {
    let uid = async |user: Option<Uuid>| -> Result<String, String> {
        let name: Option<String> = sqlx::query_scalar(
            "SELECT COALESCE(n.nc_uid, u.username)::text FROM auth.users u
               LEFT JOIN inplace.nc_uids n ON n.user_id = u.id WHERE u.id = $1",
        )
        .bind(user)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?
        .flatten();
        Ok(name.unwrap_or_default())
    };
    let actor = uid(run.actor).await?;
    // A drive of nobody in particular: whoever acts sees it in their files.
    let owner = match run.owner {
        Some(_) => uid(run.owner).await?,
        None => actor.clone(),
    };
    let id = number(state, &run).await;
    let dir = tempfile::Builder::new()
        .prefix("enoiko-flow-")
        .tempdir()
        .map_err(|e| e.to_string())?;
    let file = if placeholders(&run.command).any(|p| p == 'f') {
        local_copy(state, &run, dir.path()).await?
    } else {
        String::new()
    };
    let value = |placeholder: char| -> Option<String> {
        Some(match placeholder {
            'e' => run.event.clone(),
            'i' => id.clone(),
            'a' => actor.clone(),
            'o' => owner.clone(),
            'n' => format!("{owner}/files/{}", run.path),
            'x' => match run.old_path.as_deref() {
                Some(p) if p.starts_with('/') => p.to_owned(),
                Some(p) => format!("/{owner}/files/{p}"),
                None => String::new(),
            },
            'f' => file.clone(),
            _ => return None,
        })
    };
    let mut variables = Vec::new();
    let mut command = match &*SHELL {
        Some(shell) => {
            let (line, values) = shell_line(&run.command, value);
            let mut c = Command::new(shell);
            c.arg("-c").arg(line);
            variables = values;
            c
        }
        None => {
            let mut words = words(&run.command)?.into_iter().map(|w| fill(&w, value));
            let program = words.next().unwrap_or_default();
            let mut c = Command::new(find(&program).ok_or("its program does not exist")?);
            c.args(words);
            c
        }
    };
    let out = command
        .current_dir(dir.path())
        // The server's environment holds its secrets.
        .env_clear()
        .envs(
            ["HOME", "LANG", "TZ"]
                .into_iter()
                .filter_map(|k| Some((k, std::env::var_os(k)?))),
        )
        .env("PATH", search_path())
        .envs(variables)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let out = finish(out).await.map_err(|e| e.to_string())?;
    if out.0.success() {
        Ok(())
    } else {
        Err(format!("{}: {}", out.0, out.1))
    }
}

/// Wait for the command, and keep the start of what it complained about.
/// Something it left running in the background does not hold this up.
async fn finish(
    mut child: tokio::process::Child,
) -> std::io::Result<(std::process::ExitStatus, String)> {
    use tokio::io::AsyncReadExt;
    let mut said = Vec::new();
    let mut stderr = child.stderr.take();
    let read = async {
        let Some(pipe) = stderr.as_mut() else { return };
        let mut buffer = [0u8; 1024];
        // All of it is read, or the command would block on a full pipe.
        while let Ok(n @ 1..) = pipe.read(&mut buffer).await {
            let room = MAX_STDERR.saturating_sub(said.len());
            said.extend_from_slice(&buffer[..n.min(room)]);
        }
        std::future::pending::<()>().await;
    };
    let status = tokio::select! {
        status = child.wait() => status?,
        () = read => unreachable!("reading never ends the wait"),
    };
    // What was written just before the end may still be in the pipe.
    if let Some(pipe) = stderr.as_mut() {
        let mut rest = vec![0u8; MAX_STDERR.saturating_sub(said.len())];
        if !rest.is_empty()
            && let Ok(Ok(n)) =
                tokio::time::timeout(Duration::from_millis(50), pipe.read(&mut rest)).await
        {
            said.extend_from_slice(&rest[..n]);
        }
    }
    Ok((status, String::from_utf8_lossy(&said).trim().to_owned()))
}

/// The item's number in Nextcloud's eyes.
async fn number(state: &AppState, run: &Run) -> String {
    let Some(nc) = state.nextcloud.as_ref() else {
        return String::new();
    };
    let id = run.object_id.to_string();
    let ids = if run.object_kind == "file" {
        nc.file_ids.get_or_create_file_ids(&[&id]).await
    } else {
        nc.file_ids.get_or_create_folder_ids(&[&id]).await
    };
    ids.ok()
        .and_then(|ids| ids.get(&run.object_id).map(i64::to_string))
        .unwrap_or_default()
}

/// The file's content, under its own name, for the time the command runs.
async fn local_copy(state: &AppState, run: &Run, dir: &Path) -> Result<String, String> {
    const GONE: &str = "its file is gone";
    if run.object_kind != "file" || run.event == DELETED {
        return Err(GONE.into());
    }
    let name = run.path.rsplit('/').next().unwrap_or_default();
    if matches!(name, "" | "." | "..") {
        return Err(GONE.into());
    }
    let to = dir.join(name);
    let stream = state
        .applications
        .file_retrieval_service
        .get_file_range_stream(&run.object_id.to_string(), 0, None)
        .await
        .map_err(|e| format!("{GONE}: {}", e.message))?;
    let mut stream = Box::into_pin(stream);
    let mut file = tokio::fs::File::create(&to)
        .await
        .map_err(|e| e.to_string())?;
    while let Some(chunk) = stream.try_next().await.map_err(|e| e.to_string())? {
        file.write_all(&chunk).await.map_err(|e| e.to_string())?;
    }
    file.flush().await.map_err(|e| e.to_string())?;
    to.into_os_string().into_string().map_err(|_| GONE.into())
}

fn placeholders(command: &str) -> impl Iterator<Item = char> {
    command
        .split('%')
        .skip(1)
        .filter_map(|rest| rest.chars().next())
}

/// Put the values in. What is no placeholder stays as it is, and a value is
/// not looked at again.
fn fill(command: &str, value: impl Fn(char) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = command;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        let mut after = rest[at + 1..].chars();
        match after.next().and_then(&value) {
            Some(v) => {
                out.push_str(&v);
                rest = after.as_str();
            }
            None => {
                out.push('%');
                rest = &rest[at + 1..];
            }
        }
    }
    out + rest
}

/// What the shell is in the middle of.
#[derive(Clone, Copy, PartialEq)]
enum Within {
    Nothing,
    Single,
    Double,
    /// `(…)` or `$(…)`, where quoting starts afresh.
    Parens,
    Backticks,
}

/// The line for a shell, with a variable for each placeholder, and the
/// variables. A value is never part of the line, so the line means the same
/// whatever the value.
///
/// Where the line quotes a longer text around the placeholder, that text may
/// itself be a line for another shell (`sh -c 'scan %f'`), so the value goes
/// in as a quoted word there.
fn shell_line(
    command: &str,
    value: impl Fn(char) -> Option<String>,
) -> (String, Vec<(String, String)>) {
    let mut line = String::new();
    let mut variables: Vec<(String, String)> = Vec::new();
    let mut within = vec![Within::Nothing];
    // Where the text in single quotes starts.
    let mut opened = 0;
    let mut chars = command.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let now = within.last().copied().unwrap_or(Within::Nothing);
        if c == '%'
            && let Some(&(_, p)) = chars.peek()
            && let Some(v) = value(p)
        {
            chars.next();
            let as_word = match now {
                Within::Single => {
                    let text = command[opened..].split('\'').next().unwrap_or_default();
                    !text
                        .chars()
                        .all(|c| c.is_alphanumeric() || "%/._-+:=,@".contains(c))
                }
                Within::Double => true,
                _ => false,
            };
            let (name, v) = if as_word {
                (format!("ENOIKO_FLOW_{p}_WORD"), quoted(&v))
            } else {
                (format!("ENOIKO_FLOW_{p}"), v)
            };
            match now {
                Within::Single => line.push_str(&format!("'\"${{{name}}}\"'")),
                Within::Double => line.push_str(&format!("${{{name}}}")),
                _ => line.push_str(&format!("\"${{{name}}}\"")),
            }
            if !variables.iter().any(|(n, _)| *n == name) {
                variables.push((name, v));
            }
            continue;
        }
        line.push(c);
        match (now, c) {
            (Within::Single, '\'') | (Within::Double, '"') | (Within::Parens, ')') => {
                within.pop();
            }
            (Within::Single, _) => {}
            (_, '\\') => {
                // Escaped, so it neither opens nor closes anything.
                if let Some((_, next)) = chars.next_if(|(_, next)| *next != '%') {
                    line.push(next);
                }
            }
            (_, '`') => {
                if now == Within::Backticks {
                    within.pop();
                } else {
                    within.push(Within::Backticks);
                }
            }
            (Within::Double, '$') => {
                if let Some((_, open)) = chars.next_if(|(_, next)| *next == '(') {
                    line.push(open);
                    within.push(Within::Parens);
                }
            }
            (Within::Double, _) => {}
            (_, '\'') => {
                opened = at + 1;
                within.push(Within::Single);
            }
            (_, '"') => within.push(Within::Double),
            (_, '(') => within.push(Within::Parens),
            _ => {}
        }
    }
    (line, variables)
}

/// One word for a POSIX shell, whatever is in it.
fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// A command line as words, for want of a shell. What only a shell can do
/// is refused rather than passed on as text.
fn words(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => words.extend(word.take()),
            '\'' => {
                let w = word.get_or_insert_default();
                loop {
                    match chars.next().ok_or("A quote is not closed")? {
                        '\'' => break,
                        c => w.push(c),
                    }
                }
            }
            '"' => {
                let w = word.get_or_insert_default();
                loop {
                    match chars.next().ok_or("A quote is not closed")? {
                        '"' => break,
                        '\\' => match chars.next().ok_or("A quote is not closed")? {
                            c @ ('"' | '\\' | '$' | '`') => w.push(c),
                            c => w.extend(['\\', c]),
                        },
                        '$' | '`' => return Err(no_shell(c)),
                        c => w.push(c),
                    }
                }
            }
            '\\' => word
                .get_or_insert_default()
                .push(chars.next().ok_or("Nothing follows the last \\")?),
            '|' | '&' | ';' | '<' | '>' | '(' | ')' | '$' | '`' | '*' | '?' | '[' | '{' | '#'
            | '~' => return Err(no_shell(c)),
            c => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    Ok(words)
}

fn no_shell(c: char) -> String {
    format!("This server has no shell, so a command cannot use {c}")
}

/// Where programs are: the server's own path, which in the `scratch` image
/// is one directory, and the usual places.
fn search_path() -> std::ffi::OsString {
    let mut path = std::env::var_os("PATH").unwrap_or_default();
    if !path.is_empty() {
        path.push(":");
    }
    path.push(PATH);
    path
}

/// The program a name stands for.
fn find(program: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let runs = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if program.contains('/') {
        return Some(PathBuf::from(program)).filter(|p| p.is_absolute() && runs(p));
    }
    if program.is_empty() {
        return None;
    }
    std::env::split_paths(&search_path())
        .map(|dir| dir.join(program))
        .find(|p| p.is_absolute() && runs(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_filled_in_once_and_the_rest_stays() {
        let value = |p: char| match p {
            'n' => Some("%a".to_owned()),
            'a' => Some("it's".to_owned()),
            _ => None,
        };
        assert_eq!(fill("x %n %a %% %z %", value), "x %a it's %% %z %");
        assert_eq!(fill("%%n", value), "%%a");
        assert_eq!(quoted("it's $(id)"), r"'it'\''s $(id)'");
    }

    /// Runs the line as `execute` does.
    fn said(command: &str, name: &str) -> String {
        let value = |p: char| (p == 'n').then(|| name.to_owned());
        let (line, variables) = shell_line(command, value);
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&line)
            .env_clear()
            .env("PATH", PATH)
            .envs(variables)
            .output()
            .expect("a shell");
        String::from_utf8(out.stdout).expect("text")
    }

    /// Regression it would catch: a value written into the line's text, where
    /// quotes around the placeholder change what it means.
    #[test]
    fn a_value_stays_a_value() {
        for name in [
            "a b.txt",
            "a \"b\" c.txt",
            "it's 'so'",
            "a; b & c",
            "$HOME",
            "a\\",
            "*",
        ] {
            for line in [
                "printf %s %n",
                "printf %s '%n'",
                "printf %s x%n | cut -c2-",
                "printf %s \"$(printf %s %n)\"",
                "printf %s \"`printf %s %n`\"",
                "(printf %s %n)",
                "sh -c 'printf %s %n'",
                "sh -c \"printf %s %n\"",
            ] {
                assert_eq!(said(line, name).trim_end_matches('\n'), name, "{line}");
            }
            // As on Nextcloud, a placeholder in a quoted text is a quoted word.
            for line in ["printf %s \"%n\"", "printf %s 'to %n' | cut -c4-"] {
                assert_eq!(
                    said(line, name).trim_end_matches('\n'),
                    quoted(name),
                    "{line}"
                );
            }
        }
    }

    #[test]
    fn a_line_splits_into_words_as_in_a_shell() {
        assert_eq!(
            words(r#"/bin/tool -a 'b c' "d \"e\"" f\ g '' %n"#).unwrap(),
            ["/bin/tool", "-a", "b c", "d \"e\"", "f g", "", "%n"]
        );
        // Passed on as text these would do something else than on Nextcloud.
        for line in [
            "a | b", "a > b", "a $(b)", "a \"$b\"", "a `b`", "a; b", "a 'b",
        ] {
            assert!(words(line).is_err(), "{line}");
        }
    }
}
