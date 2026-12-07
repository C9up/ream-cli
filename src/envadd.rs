//! `env:add` -- add a variable to `.env`, `.env.example` and its validation
//! rule to the `Env.create` schema of `start/env.ts`.
//!
//! PARITY: `@adonisjs/core`'s `commands/env/add`. The name is converted to
//! SCREAMING_SNAKE_CASE, the value goes to `.env` and an empty entry to
//! `.env.example`, and the rule is `Env.schema.<type>()` -- or
//! `Env.schema.enum([...] as const)` built from the repeated `--enum-values`.
//! A missing name, value, type or enum list is asked for.
//!
//! NAMED DEVIATIONS (better than upstream):
//! - All or nothing. Upstream writes the env files, then edits `start/env.ts`,
//!   and a schema it cannot edit leaves the env files changed. Here every
//!   input is validated and the three new contents are computed before a
//!   byte is written; each file is then replaced atomically (temporary file
//!   + rename), and a failed rename restores the files already replaced.
//! - Nothing the arguments carry can reach past its slot. A line break or a
//!   control character in the value is refused (it would add a line of the
//!   caller's choosing to `.env`); a value Node's `.env` parser would not read
//!   back as given (`#`, surrounding spaces, a leading quote) is written in
//!   single quotes, or backquotes when it holds a single quote; that parser
//!   keeps both verbatim. An enum value is written as an escaped single-quoted
//!   string. Upstream interpolates both raw. As upstream, `$VAR` references
//!   and identifiers such as `file:` in the value are left to the loader.
//! - A name already in SCREAMING_SNAKE_CASE is kept as typed: upstream's
//!   conversion splits digits from letters, so `S3_BUCKET` became
//!   `S_3_BUCKET` and `OAUTH2_ID` became `OAUTH_2_ID`. A name that does not
//!   come out as a valid identifier (`1ABC`, non-ASCII) is refused.
//! - `.env` is created (owner-only) when missing, as `generate:key` and the
//!   configure codemods do; upstream's editor skips a missing file, losing
//!   the value. `.env.example` is still only edited where the project has one.
//! - The files are those of the current directory, as for `generate:key`;
//!   `ENV_PATH` is not read.

use std::path::{Path, PathBuf};

const TYPES: [&str; 5] = ["string", "secret", "boolean", "number", "enum"];

/// What `ream env:add` was told on the command line.
pub struct EnvAddArgs {
    pub name: Option<String>,
    pub value: Option<String>,
    pub var_type: Option<String>,
    pub enum_values: Vec<String>,
}

/// A character `.env` and a TypeScript string cannot hold on one line, or
/// that would make the terminal or an editor show something else.
fn is_unsafe_char(c: char) -> bool {
    c.is_control() || c == '\u{2028}' || c == '\u{2029}'
}

/// The words upstream's `snakeCase` (case-anything) cuts a name without
/// spaces into: a lowercase run, a digit run, a capitalised word, or an
/// uppercase run that leaves its last letter to a following lowercase run
/// (`APIKey` -> `API`, `Key`). Everything else separates words.
fn split_words(name: &str) -> Vec<&str> {
    let bytes = name.as_bytes();
    let run = |from: usize, keep: fn(&u8) -> bool| {
        from + bytes[from..].iter().take_while(|b| keep(b)).count()
    };
    let mut words = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        let end = if byte.is_ascii_lowercase() {
            run(i, u8::is_ascii_lowercase)
        } else if byte.is_ascii_digit() {
            run(i, u8::is_ascii_digit)
        } else if byte.is_ascii_uppercase() {
            if bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase) {
                run(i + 1, u8::is_ascii_lowercase)
            } else {
                let end = run(i, u8::is_ascii_uppercase);
                if bytes.get(end).is_some_and(u8::is_ascii_lowercase) {
                    end - 1
                } else {
                    end
                }
            }
        } else {
            i += 1;
            continue;
        };
        words.push(&name[i..end]);
        i = end;
    }
    words
}

/// Upstream's `string.snakeCase(name).toUpperCase()`, for an ASCII name with
/// no control character. With a space in it, the words are the space-separated
/// chunks stripped of anything not alphanumeric (`api key` -> `API_KEY`).
fn snake_upper(name: &str) -> String {
    let trimmed = name.trim();
    let snake = if trimmed.contains(' ') {
        trimmed
            .split(' ')
            .filter(|chunk| !chunk.is_empty())
            .map(|chunk| {
                chunk
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .collect::<String>()
            })
            .enumerate()
            .filter_map(|(i, part)| match (i, part.is_empty()) {
                (0, _) => Some(part),
                (_, true) => None,
                (_, false) => Some(format!("_{part}")),
            })
            .collect::<String>()
    } else {
        split_words(trimmed).join("_")
    };
    snake.to_ascii_uppercase()
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_uppercase() || c == '_')
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// The variable name as it is written: converted to SCREAMING_SNAKE_CASE
/// unless it already is, and refused unless the result is an identifier.
pub(crate) fn normalize_name(input: &str) -> Result<String, String> {
    if input.chars().any(|c| !c.is_ascii() || is_unsafe_char(c)) {
        return Err(format!(
            "Invalid variable name {input:?}. Use ASCII letters, digits and underscores."
        ));
    }
    let trimmed = input.trim();
    let name = if trimmed.starts_with(|c: char| c.is_ascii_uppercase()) && is_identifier(trimmed) {
        trimmed.to_string()
    } else {
        snake_upper(trimmed)
    };
    if !is_identifier(&name) {
        return Err(format!(
            "Invalid variable name {input:?} (converted to {name:?}). A name starts with a \
             letter or an underscore, followed by letters, digits or underscores."
        ));
    }
    Ok(name)
}

/// The text written after `NAME=` in `.env`, so that Node's `.env` parser
/// (which the framework loads with) reads back exactly `value`.
///
/// Unquoted, that parser cuts the value at `#`, trims its spaces and opens a
/// quoted (possibly multi-line) value at a leading quote; single quotes and
/// backquotes keep everything between them verbatim (double quotes expand
/// `\n`, so they are not used). A value that needs quoting and holds both a
/// single quote and a backquote cannot be written on one line, nor can a
/// line break.
pub(crate) fn env_file_value(value: &str) -> Result<String, String> {
    if value.chars().any(is_unsafe_char) {
        return Err(
            "The value contains a line break or a control character: .env holds one \
             variable per line, and it would add lines of its own."
                .to_string(),
        );
    }
    let verbatim =
        !value.starts_with(['"', '\'', '`']) && !value.contains('#') && value.trim() == value;
    if verbatim {
        Ok(value.to_string())
    } else if !value.contains('\'') {
        Ok(format!("'{value}'"))
    } else if !value.contains('`') {
        Ok(format!("`{value}`"))
    } else {
        Err(
            "The value needs quoting in .env (a '#', surrounding spaces or a leading quote) \
             and contains both a single quote and a backquote, one of which would end the \
             quoted value. Edit .env by hand."
                .to_string(),
        )
    }
}

/// `value` as a single-quoted TypeScript string: a backslash or a quote is
/// escaped, so nothing in it ends the string. Line terminators are refused
/// before this is reached; `${` means nothing between single quotes.
fn ts_string(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('\'', "\\'");
    format!("'{escaped}'")
}

fn invalid_type(var_type: &str) -> String {
    format!(
        "Invalid type {var_type:?}. Must be one of {}",
        TYPES.join(", ")
    )
}

/// The validation rule written into the schema for `var_type`.
pub(crate) fn validation_rule(var_type: &str, enum_values: &[String]) -> Result<String, String> {
    match var_type {
        "string" | "secret" | "boolean" | "number" => Ok(format!("Env.schema.{var_type}()")),
        "enum" => {
            if enum_values.is_empty() {
                return Err("An enum needs its values: repeat --enum-values for each.".to_string());
            }
            // An empty choice can never be met: the schema reads an empty
            // value as a missing one.
            if enum_values.iter().any(|value| value.is_empty()) {
                return Err("An enum value cannot be empty.".to_string());
            }
            if enum_values
                .iter()
                .any(|value| value.chars().any(is_unsafe_char))
            {
                return Err(
                    "An enum value cannot contain a line break or a control character.".to_string(),
                );
            }
            let values: Vec<String> = enum_values.iter().map(|v| ts_string(v)).collect();
            Ok(format!("Env.schema.enum([{}] as const)", values.join(", ")))
        }
        other => Err(invalid_type(other)),
    }
}

/// What adding the rule to `start/env.ts` comes to.
#[derive(Debug, PartialEq)]
pub(crate) enum SchemaEdit {
    /// The rule was appended; the new text of the file.
    Added(String),
    /// The variable already has this rule.
    Present,
    /// The variable already has another rule, which is kept as it is.
    Kept,
}

/// Add `name: rule` to the `Env.create` schema of `src`, after a blank line,
/// as upstream's `defineEnvValidations` does with no leading comment. An
/// existing rule is never replaced (upstream replaces only with
/// `overwriteExisting`, which `env:add` never sets).
pub(crate) fn define_env_validation(
    src: &str,
    name: &str,
    rule: &str,
) -> Result<SchemaEdit, String> {
    let (open, close) = crate::tssource::locate_env_schema(src)?;
    let existing = crate::tssource::properties(src.as_bytes(), open, close)
        .into_iter()
        .find(|property| property.key == name);
    if let Some(property) = existing {
        let squash = |text: &str| text.split_whitespace().collect::<String>();
        let current = &src[property.value_start..property.value_end];
        return Ok(if squash(current) == squash(rule) {
            SchemaEdit::Present
        } else {
            SchemaEdit::Kept
        });
    }
    let eol = crate::tssource::line_ending(src);
    Ok(SchemaEdit::Added(crate::tssource::append_to_literal(
        src,
        open,
        close,
        eol,
        |indent| vec![format!("{indent}{name}: {rule},")],
        true,
    )))
}

/// One file to replace.
struct FileWrite {
    path: PathBuf,
    /// The content to put back when a later file fails; `None` when the file
    /// did not exist and is removed instead.
    original: Option<String>,
    content: String,
    /// The mode the file ends with: its own when it exists.
    mode: u32,
}

/// The writes `env:add` comes to, computed before any of them is made.
pub(crate) struct Plan {
    writes: Vec<FileWrite>,
    /// The variable already had another rule in `start/env.ts`.
    kept_rule: bool,
}

/// The mode of the regular file at `path`, or `fallback` when it is absent.
fn mode_or(path: &Path, fallback: u32) -> Result<u32, String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::symlink_metadata(path) {
            Ok(meta) => Ok(meta.permissions().mode() & 0o7777),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(fallback),
            Err(e) => Err(format!("Failed to inspect {}: {}", path.display(), e)),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(fallback)
    }
}

/// Refuse a `start` directory that resolves outside the project: a cloned
/// repository decides what `start` is, and a link would carry the write into
/// any file of the user's account.
fn ensure_inside(root: &Path, dir: &Path) -> Result<(), String> {
    let base = if root.as_os_str().is_empty() {
        Path::new(".")
    } else {
        root
    };
    let base = std::fs::canonicalize(base)
        .map_err(|e| format!("Failed to resolve the project directory: {e}"))?;
    match std::fs::canonicalize(dir) {
        Ok(real) if real.starts_with(&base) => Ok(()),
        Ok(_) => Err(format!(
            "Refusing to write through {}: it resolves outside the project.",
            dir.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Failed to resolve {}: {}", dir.display(), e)),
    }
}

/// Every check and every new content, before anything is written: a refusal
/// at any step leaves the project as it was.
pub(crate) fn plan(root: &Path, name: &str, env_value: &str, rule: &str) -> Result<Plan, String> {
    use crate::commands::{read_regular_file, regular_file_or_absent};

    let env_path = root.join(".env");
    let example_path = root.join(".env.example");
    let start_dir = root.join("start");
    let schema_path = start_dir.join("env.ts");
    let by_hand = format!(
        "Add the following code inside Env.create() in \"start/env.ts\":\n\n  {name}: {rule},"
    );

    let env_present = regular_file_or_absent(&env_path)?;
    let example_present = regular_file_or_absent(&example_path)?;
    ensure_inside(root, &start_dir)?;
    if !regular_file_or_absent(&schema_path)? {
        return Err(format!(
            "Could not find source file at path: \"start/env.ts\". {by_hand}"
        ));
    }

    let schema = read_regular_file(&schema_path)?;
    let edit = define_env_validation(&schema, name, rule).map_err(|e| format!("{e} {by_hand}"))?;

    let mut writes = Vec::new();
    let env = if env_present {
        Some(read_regular_file(&env_path)?)
    } else {
        None
    };
    let updated = crate::envfile::upsert_env_var(env.as_deref().unwrap_or(""), name, env_value);
    if env.as_deref() != Some(updated.as_str()) {
        writes.push(FileWrite {
            mode: mode_or(&env_path, 0o600)?,
            path: env_path,
            original: env,
            content: updated,
        });
    }
    if example_present {
        let example = read_regular_file(&example_path)?;
        let updated = crate::envfile::upsert_env_var(&example, name, "");
        if updated != example {
            writes.push(FileWrite {
                mode: mode_or(&example_path, 0o644)?,
                path: example_path,
                original: Some(example),
                content: updated,
            });
        }
    }
    let kept_rule = edit == SchemaEdit::Kept;
    if let SchemaEdit::Added(content) = edit {
        writes.push(FileWrite {
            mode: mode_or(&schema_path, 0o644)?,
            path: schema_path,
            original: Some(schema),
            content,
        });
    }
    Ok(Plan { writes, kept_rule })
}

/// Write `content` to a new temporary file beside `path`, with `mode`.
///
/// Created owner-only and exclusively (a planted file or link fails the
/// open), given its final mode once the content is on disk.
fn stage(path: &Path, content: &str, mode: u32) -> Result<PathBuf, String> {
    use std::io::Write;

    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let temp = path.with_file_name(format!(
        "{file_name}.ream-tmp-{}-{nanos}",
        std::process::id()
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(&temp)
        .map_err(|e| format!("Failed to write {}: {}", path.display(), e))?;
    let written = file.write_all(content.as_bytes()).and_then(|()| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        file.sync_all()
    });
    if let Err(e) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("Failed to write {}: {}", path.display(), e));
    }
    Ok(temp)
}

/// Put back the files already replaced, newest first; the names of those
/// that could not be.
fn restore(done: &[FileWrite]) -> Vec<String> {
    let mut failed = Vec::new();
    for write in done.iter().rev() {
        let restored = match &write.original {
            Some(original) => stage(&write.path, original, write.mode).and_then(|temp| {
                std::fs::rename(&temp, &write.path).map_err(|e| {
                    let _ = std::fs::remove_file(&temp);
                    e.to_string()
                })
            }),
            None => std::fs::remove_file(&write.path).map_err(|e| e.to_string()),
        };
        if restored.is_err() {
            failed.push(write.path.display().to_string());
        }
    }
    failed
}

/// Make the writes of `plan`: every temporary file first, then the renames.
/// A failure while staging removes the staged files; a failed rename also
/// restores the files already replaced.
pub(crate) fn apply(plan: &Plan) -> Result<(), String> {
    let mut staged: Vec<PathBuf> = Vec::new();
    for write in &plan.writes {
        match stage(&write.path, &write.content, write.mode) {
            Ok(temp) => staged.push(temp),
            Err(e) => {
                for temp in &staged {
                    let _ = std::fs::remove_file(temp);
                }
                return Err(format!("{e}\n  Nothing was changed."));
            }
        }
    }
    for (index, (write, temp)) in plan.writes.iter().zip(&staged).enumerate() {
        if let Err(e) = std::fs::rename(temp, &write.path) {
            for temp in &staged[index..] {
                let _ = std::fs::remove_file(temp);
            }
            let failed = restore(&plan.writes[..index]);
            let outcome = if failed.is_empty() {
                "Nothing was changed.".to_string()
            } else {
                format!(
                    "Could not restore {}: check them by hand.",
                    failed.join(", ")
                )
            };
            return Err(format!(
                "Failed to write {}: {}\n  {outcome}",
                write.path.display(),
                e
            ));
        }
    }
    Ok(())
}

/// A prompt needs a terminal to read from; without one, say which argument
/// to pass instead of failing on a raw I/O error.
fn ensure_terminal(what: &str, instead: &str) -> Result<(), String> {
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() {
        Ok(())
    } else {
        Err(format!(
            "Cannot prompt for {what} without a terminal. {instead}"
        ))
    }
}

fn prompt_failed(what: &str) -> impl Fn(dialoguer::Error) -> String + '_ {
    move |e| format!("Cannot prompt for {what}: {e}")
}

fn prompt_name() -> Result<String, String> {
    ensure_terminal("the variable name", "Pass it as the first argument.")?;
    let name: String = dialoguer::Input::new()
        .with_prompt("Enter the variable name")
        .validate_with(|input: &String| normalize_name(input).map(|_| ()))
        .interact_text()
        .map_err(prompt_failed("the variable name"))?;
    normalize_name(&name)
}

fn prompt_value() -> Result<String, String> {
    ensure_terminal("the variable value", "Pass it as the second argument.")?;
    dialoguer::Input::new()
        .with_prompt("Enter the variable value")
        .allow_empty(true)
        .interact_text()
        .map_err(prompt_failed("the variable value"))
}

fn prompt_type() -> Result<String, String> {
    ensure_terminal("the variable type", "Pass --type.")?;
    let index = dialoguer::Select::new()
        .with_prompt("Select the variable type")
        .items(TYPES)
        .default(0)
        .interact()
        .map_err(prompt_failed("the variable type"))?;
    Ok(TYPES[index].to_string())
}

fn prompt_enum_values() -> Result<Vec<String>, String> {
    ensure_terminal("the enum values", "Repeat --enum-values for each value.")?;
    let answer: String = dialoguer::Input::new()
        .with_prompt("Enter the enum values separated by a comma")
        .interact_text()
        .map_err(prompt_failed("the enum values"))?;
    Ok(answer
        .split(',')
        .map(|value| value.trim().to_string())
        .collect())
}

/// `ream env:add [name] [value] [--type] [--enum-values ...]`.
pub fn run(args: EnvAddArgs) -> Result<(), String> {
    if !Path::new("package.json").exists() {
        return Err("Not in a Ream project (no package.json found)".to_string());
    }
    // Checked before any prompt: answering three questions to learn that the
    // flag was misspelled helps nobody.
    if let Some(var_type) = &args.var_type {
        if !TYPES.contains(&var_type.as_str()) {
            return Err(invalid_type(var_type));
        }
    }

    // An empty argument is asked for, as upstream's `if (!this.name)` does.
    let name = match args.name.filter(|name| !name.is_empty()) {
        Some(name) => normalize_name(&name)?,
        None => prompt_name()?,
    };
    let value = match args.value.filter(|value| !value.is_empty()) {
        Some(value) => value,
        None => prompt_value()?,
    };
    let env_value = env_file_value(&value)?;
    let var_type = match args.var_type {
        Some(var_type) => var_type,
        None => prompt_type()?,
    };
    let enum_values = if var_type == "enum" && args.enum_values.is_empty() {
        prompt_enum_values()?
    } else {
        args.enum_values
    };
    let rule = validation_rule(&var_type, &enum_values)?;

    let plan = plan(Path::new(""), &name, &env_value, &rule)?;
    apply(&plan)?;

    crate::ui::action_done("update .env file");
    crate::ui::action_done("update start/env.ts file");
    if plan.kept_rule {
        crate::ui::warning(&format!(
            "{name} validation already exists in start/env.ts and was not replaced"
        ));
    }
    crate::ui::success("Environment variable added successfully");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_converted_the_way_upstream_converts_them() {
        for (input, expected) in [
            ("apiKey", "API_KEY"),
            ("api_key", "API_KEY"),
            ("api-key", "API_KEY"),
            ("api key", "API_KEY"),
            ("  api   key ", "API_KEY"),
            ("APIKey", "API_KEY"),
            ("myAPIKey", "MY_API_KEY"),
            ("$catDog", "CAT_DOG"),
            ("fooBar baz", "FOOBAR_BAZ"),
            ("$$ foo", "_FOO"),
            ("a.b.c", "A_B_C"),
            ("s3Bucket", "S_3_BUCKET"),
        ] {
            assert_eq!(normalize_name(input).as_deref(), Ok(expected), "{input}");
        }
    }

    #[test]
    fn a_screaming_snake_name_is_kept_as_typed() {
        // Upstream turns these into S_3_BUCKET and OAUTH_2_CLIENT_ID.
        for name in [
            "S3_BUCKET",
            "AWS_S3_BUCKET",
            "OAUTH2_CLIENT_ID",
            "FOO__BAR",
            "HTTP2",
        ] {
            assert_eq!(normalize_name(name).as_deref(), Ok(name));
        }
    }

    #[test]
    fn a_name_that_is_not_an_identifier_is_refused() {
        for input in [
            "1abc",
            "",
            "$$$",
            "caf\u{e9}",
            "A\nB=evil",
            "A\u{1b}[2J",
            "A\u{2028}B",
        ] {
            assert!(normalize_name(input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn a_plain_value_is_written_as_is() {
        for value in [
            "postgres://u:p@h:5432/db",
            "",
            "a=b",
            "$OTHER",
            "it's",
            "x\"y",
        ] {
            assert_eq!(env_file_value(value).as_deref(), Ok(value));
        }
    }

    #[test]
    fn a_value_the_parser_would_alter_is_single_quoted() {
        assert_eq!(env_file_value("pa#ss").as_deref(), Ok("'pa#ss'"));
        assert_eq!(env_file_value(" padded ").as_deref(), Ok("' padded '"));
        assert_eq!(env_file_value("\"open").as_deref(), Ok("'\"open'"));
        assert_eq!(env_file_value("`tick").as_deref(), Ok("'`tick'"));
        assert_eq!(env_file_value("'it' #1").as_deref(), Ok("`'it' #1`"));
    }

    #[test]
    fn a_value_that_cannot_stay_on_one_line_is_refused() {
        for value in [
            "a\nINJECTED=1",
            "a\rb",
            "a\0b",
            "a\u{2028}b",
            "a\tb",
            "'q` #x",
        ] {
            assert!(env_file_value(value).is_err(), "{value:?}");
        }
    }

    #[test]
    fn every_type_has_its_rule() {
        let none: [String; 0] = [];
        assert_eq!(
            validation_rule("string", &none).unwrap(),
            "Env.schema.string()"
        );
        assert_eq!(
            validation_rule("secret", &none).unwrap(),
            "Env.schema.secret()"
        );
        assert_eq!(
            validation_rule("boolean", &none).unwrap(),
            "Env.schema.boolean()"
        );
        assert_eq!(
            validation_rule("number", &none).unwrap(),
            "Env.schema.number()"
        );
        let levels = ["debug", "info"].map(String::from);
        assert_eq!(
            validation_rule("enum", &levels).unwrap(),
            "Env.schema.enum(['debug', 'info'] as const)"
        );
        assert!(validation_rule("date", &none)
            .unwrap_err()
            .contains("Must be one of string, secret, boolean, number, enum"));
    }

    #[test]
    fn an_enum_value_cannot_leave_its_string() {
        let values = ["a', process.exit(1), '", "b\\", "${x}"].map(String::from);
        assert_eq!(
            validation_rule("enum", &values).unwrap(),
            "Env.schema.enum(['a\\', process.exit(1), \\'', 'b\\\\', '${x}'] as const)"
        );
        for bad in [vec![], vec![String::new()], vec!["a\nb".to_string()]] {
            assert!(validation_rule("enum", &bad).is_err(), "{bad:?}");
        }
    }

    const SCHEMA: &str = "import { Env } from '@c9up/ream'\n\n\
        export default await Env.create(new URL('../', import.meta.url), {\n  \
        APP_NAME: Env.schema.string(),\n  \
        PORT: Env.schema.number(),\n\
        })\n";

    #[test]
    fn a_rule_is_appended_after_a_blank_line() {
        let edit = define_env_validation(SCHEMA, "API_KEY", "Env.schema.secret()").unwrap();
        assert_eq!(
            edit,
            SchemaEdit::Added(SCHEMA.replace(
                "  PORT: Env.schema.number(),\n",
                "  PORT: Env.schema.number(),\n\n  API_KEY: Env.schema.secret(),\n"
            ))
        );
    }

    #[test]
    fn an_existing_rule_is_never_replaced() {
        assert_eq!(
            define_env_validation(SCHEMA, "PORT", "Env.schema.number( )"),
            Ok(SchemaEdit::Present)
        );
        assert_eq!(
            define_env_validation(SCHEMA, "PORT", "Env.schema.string()"),
            Ok(SchemaEdit::Kept)
        );
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ream-env-add-unit-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos())
            ));
            std::fs::create_dir_all(path.join("start")).unwrap();
            Self(path)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The renames are the last step, and one can still fail: every file
    /// already replaced is put back, and no temporary file is left behind.
    #[test]
    fn a_failed_rename_restores_the_files_already_replaced() {
        let dir = Dir::new("rollback");
        let root = dir.0.as_path();
        std::fs::write(root.join(".env.example"), "PORT=\n").unwrap();
        std::fs::write(root.join("start/env.ts"), SCHEMA).unwrap();

        let plan = plan(root, "API_KEY", "s3cret", "Env.schema.secret()").unwrap();
        assert_eq!(plan.writes.len(), 3);
        // The schema becomes a non-empty directory after the plan was made:
        // its rename fails once `.env` and `.env.example` are replaced.
        std::fs::remove_file(root.join("start/env.ts")).unwrap();
        std::fs::create_dir_all(root.join("start/env.ts/inner")).unwrap();

        let error = apply(&plan).unwrap_err();
        assert!(error.contains("start/env.ts"), "{error}");
        assert!(error.contains("Nothing was changed."), "{error}");
        assert!(!root.join(".env").exists(), "the created .env is removed");
        assert_eq!(
            std::fs::read_to_string(root.join(".env.example")).unwrap(),
            "PORT=\n"
        );
        let mut left: Vec<String> = std::fs::read_dir(root)
            .unwrap()
            .chain(std::fs::read_dir(root.join("start")).unwrap())
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, [".env.example", "env.ts", "start"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Dir::new("mode");
        let root = dir.0.as_path();
        let env = root.join(".env");
        std::fs::write(&env, "PORT=3000\n").unwrap();
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::fs::write(root.join("start/env.ts"), SCHEMA).unwrap();

        apply(&plan(root, "HOST", "localhost", "Env.schema.string()").unwrap()).unwrap();
        let meta = std::fs::metadata(&env).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o640);
        assert_eq!(
            std::fs::read_to_string(&env).unwrap(),
            "PORT=3000\nHOST=localhost\n"
        );
    }
}
