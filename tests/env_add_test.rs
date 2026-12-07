//! `ream env:add`: the variable reaches `.env`, `.env.example` and the
//! `Env.create` schema of `start/env.ts` together, or none of them.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const SCHEMA: &str = "import { Env } from '@c9up/ream'\n\n\
export default await Env.create(new URL('../', import.meta.url), {\n  \
APP_NAME: Env.schema.string(),\n  \
// Signs cookies, sessions and CSRF tokens.\n  \
APP_KEY: Env.schema.secret(),\n  \
NODE_ENV: Env.schema.enum(['development', 'production', 'test'] as const),\n  \
PORT: Env.schema.number(),\n\
})\n";

const ENV: &str = "APP_NAME=fixture\nPORT=3333\n";
const EXAMPLE: &str = "APP_NAME=\nPORT=\n";

struct TempProject {
    path: PathBuf,
}

impl TempProject {
    /// A project with a `.env`, a `.env.example` and the scaffolded schema.
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ream-env-add-test-{}-{}-{}",
            label,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(path.join("start")).expect("create temp dir");
        std::fs::write(path.join("package.json"), r#"{ "name": "fixture" }"#).unwrap();
        std::fs::write(path.join(".env"), ENV).unwrap();
        std::fs::write(path.join(".env.example"), EXAMPLE).unwrap();
        std::fs::write(path.join("start/env.ts"), SCHEMA).unwrap();
        Self { path }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_ream"))
            .arg("env:add")
            .args(args)
            .current_dir(&self.path)
            .env_remove("NODE_ENV")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .output()
            .expect("spawn ream env:add")
    }

    fn add(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr)
    }

    /// Run a command that must fail; its stderr.
    fn refuse(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.path.join(rel)).unwrap_or_default()
    }

    /// The three files hold what they held before the command, and nothing
    /// else was left in the project.
    fn assert_untouched(&self) {
        assert_eq!(self.read(".env"), ENV);
        assert_eq!(self.read(".env.example"), EXAMPLE);
        assert_eq!(self.read("start/env.ts"), SCHEMA);
        assert_eq!(
            entries(&self.path),
            [".env", ".env.example", "package.json", "start"]
        );
        assert_eq!(entries(&self.path.join("start")), ["env.ts"]);
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|list| {
            list.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// The schema with `line` added the way upstream's codemod adds it.
fn schema_with(line: &str) -> String {
    SCHEMA.replace(
        "  PORT: Env.schema.number(),\n",
        &format!("  PORT: Env.schema.number(),\n\n  {line}\n"),
    )
}

#[test]
fn each_type_writes_the_three_files() {
    for (var_type, rule) in [
        ("string", "Env.schema.string()"),
        ("secret", "Env.schema.secret()"),
        ("boolean", "Env.schema.boolean()"),
        ("number", "Env.schema.number()"),
    ] {
        let p = TempProject::new(var_type);
        let output = p.add(&["myValue", "42", "--type", var_type]);
        assert_eq!(p.read(".env"), format!("{ENV}MY_VALUE=42\n"));
        assert_eq!(p.read(".env.example"), format!("{EXAMPLE}MY_VALUE=\n"));
        assert_eq!(
            p.read("start/env.ts"),
            schema_with(&format!("MY_VALUE: {rule},"))
        );
        assert_eq!(
            output,
            "DONE:    update .env file\n\
             DONE:    update start/env.ts file\n\
             [ success ] Environment variable added successfully\n"
        );
    }
}

#[test]
fn an_enum_takes_each_repeated_value() {
    let p = TempProject::new("enum");
    p.add(&[
        "log level",
        "info",
        "--type=enum",
        "--enum-values",
        "debug",
        "--enum-values=info",
    ]);
    assert_eq!(p.read(".env"), format!("{ENV}LOG_LEVEL=info\n"));
    assert_eq!(
        p.read("start/env.ts"),
        schema_with("LOG_LEVEL: Env.schema.enum(['debug', 'info'] as const),")
    );
}

#[test]
fn an_existing_variable_gets_its_new_value_and_keeps_its_rule() {
    let p = TempProject::new("existing");
    let output = p.add(&["PORT", "8080", "--type", "string"]);
    assert_eq!(p.read(".env"), "APP_NAME=fixture\nPORT=8080\n");
    assert_eq!(p.read(".env.example"), EXAMPLE);
    assert_eq!(p.read("start/env.ts"), SCHEMA);
    assert!(
        output.contains("PORT validation already exists in start/env.ts and was not replaced"),
        "{output}"
    );

    // The same rule is nothing to report.
    let output = p.add(&["PORT", "9090", "--type", "number"]);
    assert_eq!(p.read(".env"), "APP_NAME=fixture\nPORT=9090\n");
    assert!(!output.contains("already exists"), "{output}");
}

#[cfg(unix)]
#[test]
fn a_missing_env_is_created_owner_only_and_a_missing_example_stays_missing() {
    use std::os::unix::fs::PermissionsExt;

    let p = TempProject::new("create");
    std::fs::remove_file(p.path.join(".env")).unwrap();
    std::fs::remove_file(p.path.join(".env.example")).unwrap();
    p.add(&["API_KEY", "s3cret", "--type", "secret"]);
    assert_eq!(p.read(".env"), "API_KEY=s3cret\n");
    let mode = std::fs::metadata(p.path.join(".env"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(!p.path.join(".env.example").exists());
    assert_eq!(
        p.read("start/env.ts"),
        schema_with("API_KEY: Env.schema.secret(),")
    );
}

/// Node's `.env` parser is what the framework loads `.env` with: every value
/// written must come back from it exactly as it was given.
#[test]
fn every_written_value_reads_back_as_given() {
    let values = [
        "plain",
        "pa#ss",
        " padded ",
        "\"leading double",
        "'leading single",
        "`leading tick",
        "it's",
        "a=b c",
        "'single' # and spaces ",
        "$REFERENCE_LEFT_TO_THE_LOADER",
        "\\n stays two characters",
    ];
    let p = TempProject::new("roundtrip");
    for (index, value) in values.iter().enumerate() {
        p.add(&[&format!("VALUE_{index}"), value, "--type", "string"]);
    }
    let output = Command::new("node")
        .args([
            "-e",
            "const env = require('node:util').parseEnv(require('node:fs').readFileSync('.env', 'utf8'));\
             process.stdout.write(JSON.stringify(env))",
        ])
        .current_dir(&p.path)
        .output()
        .expect("node runs the integration tests");
    assert!(output.status.success(), "{output:?}");
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    for (index, value) in values.iter().enumerate() {
        assert_eq!(
            parsed[format!("VALUE_{index}")],
            *value,
            "{}",
            p.read(".env")
        );
    }
    assert_eq!(parsed["PORT"], "3333");
}

#[test]
fn a_value_cannot_add_a_line_to_env() {
    let p = TempProject::new("value-injection");
    for (value, reason) in [
        ("x\nAPP_KEY=attacker", "line break"),
        ("x\rAPP_KEY=attacker", "line break"),
        ("x\u{2028}y", "line break"),
        ("'q` #c", "both a single quote and a backquote"),
    ] {
        let stderr = p.refuse(&["TOKEN", value, "--type", "string"]);
        assert!(stderr.contains(reason), "{value:?}: {stderr}");
        p.assert_untouched();
    }
}

#[test]
fn a_name_cannot_carry_anything_but_an_identifier() {
    let p = TempProject::new("name-injection");
    for name in ["A=1\nAPP_KEY", "A\u{2028}B", "1abc", "caf\u{e9}", "$$$"] {
        let stderr = p.refuse(&[name, "v", "--type", "string"]);
        assert!(
            stderr.contains("Invalid variable name"),
            "{name:?}: {stderr}"
        );
        p.assert_untouched();
    }

    // Upstream's conversion drops what is not a letter or a digit, so code in
    // a name comes out as part of an identifier.
    p.add(&["A: process.exit(1), B", "v", "--type", "string"]);
    assert_eq!(p.read(".env"), format!("{ENV}A_PROCESSEXIT1_B=v\n"));
    assert_eq!(
        p.read("start/env.ts"),
        schema_with("A_PROCESSEXIT1_B: Env.schema.string(),")
    );
}

#[test]
fn an_enum_value_stays_inside_its_string() {
    let p = TempProject::new("enum-injection");
    let stderr = p.refuse(&["MODE", "a", "--type=enum", "--enum-values=a\nb"]);
    assert!(stderr.contains("line break"), "{stderr}");
    p.assert_untouched();

    // A quote, a backslash and `${` are written escaped, not refused.
    p.add(&[
        "MODE",
        "a",
        "--type=enum",
        "--enum-values=a', process.exit(1), '",
        "--enum-values=b\\",
        "--enum-values=${x}",
    ]);
    assert_eq!(
        p.read("start/env.ts"),
        schema_with(
            "MODE: Env.schema.enum(['a\\', process.exit(1), \\'', 'b\\\\', '${x}'] as const),"
        )
    );
}

#[test]
fn an_invalid_type_fails_before_anything_is_asked_or_written() {
    let p = TempProject::new("type");
    let stderr = p.refuse(&["A", "1", "--type", "date"]);
    assert!(
        stderr.contains(
            "Invalid type \"date\". Must be one of string, secret, boolean, number, enum"
        ),
        "{stderr}"
    );
    let stderr = p.refuse(&["A", "1", "--type", "enum"]);
    assert!(stderr.contains("without a terminal"), "{stderr}");
    p.assert_untouched();
}

#[test]
fn a_missing_argument_without_a_terminal_is_an_error_not_a_hang() {
    let p = TempProject::new("prompt");
    for (args, hint) in [
        (vec![], "Pass it as the first argument."),
        (vec!["A"], "Pass it as the second argument."),
        (vec!["A", "1"], "Pass --type."),
    ] {
        let stderr = p.refuse(&args);
        assert!(stderr.contains(hint), "{args:?}: {stderr}");
    }
    p.assert_untouched();
}

#[test]
fn a_schema_that_cannot_be_edited_leaves_every_file_alone() {
    let p = TempProject::new("no-create");
    let schema = p.path.join("start/env.ts");
    std::fs::write(&schema, "export default {}\n").unwrap();
    let stderr = p.refuse(&["API_KEY", "s3cret", "--type", "secret"]);
    assert!(
        stderr.contains("Cannot find Env.create statement in the file."),
        "{stderr}"
    );
    assert!(stderr.contains("API_KEY: Env.schema.secret(),"), "{stderr}");
    assert_eq!(p.read(".env"), ENV);
    assert_eq!(p.read(".env.example"), EXAMPLE);

    std::fs::write(&schema, "export default await Env.create(root, schema)\n").unwrap();
    let stderr = p.refuse(&["API_KEY", "s3cret", "--type", "secret"]);
    assert!(stderr.contains("not an object literal"), "{stderr}");
    assert_eq!(p.read(".env"), ENV);

    std::fs::remove_file(&schema).unwrap();
    let stderr = p.refuse(&["API_KEY", "s3cret", "--type", "secret"]);
    assert!(
        stderr.contains("Could not find source file at path: \"start/env.ts\""),
        "{stderr}"
    );
    assert_eq!(p.read(".env"), ENV);
    assert_eq!(p.read(".env.example"), EXAMPLE);
}

#[test]
fn outside_a_project_nothing_happens() {
    let p = TempProject::new("no-project");
    std::fs::remove_file(p.path.join("package.json")).unwrap();
    let stderr = p.refuse(&["A", "1", "--type", "string"]);
    assert!(stderr.contains("Not in a Ream project"), "{stderr}");
    assert_eq!(p.read(".env"), ENV);
}

#[cfg(unix)]
#[test]
fn a_link_is_never_written_through() {
    let outside = TempProject::new("outside");
    for target in [".env", ".env.example", "start/env.ts"] {
        let p = TempProject::new("link");
        let victim = outside.path.join("victim");
        std::fs::write(&victim, "precious\n").unwrap();
        let link = p.path.join(target);
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&victim, &link).unwrap();

        let stderr = p.refuse(&["A", "1", "--type", "string"]);
        assert!(stderr.contains("symbolic link"), "{target}: {stderr}");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious\n");
        for other in [".env", ".env.example", "start/env.ts"] {
            if other != target {
                let original = match other {
                    ".env" => ENV,
                    ".env.example" => EXAMPLE,
                    _ => SCHEMA,
                };
                assert_eq!(p.read(other), original, "{target} -> {other}");
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn a_start_directory_outside_the_project_is_refused() {
    let outside = TempProject::new("outside-start");
    let p = TempProject::new("start-link");
    std::fs::remove_dir_all(p.path.join("start")).unwrap();
    std::os::unix::fs::symlink(outside.path.join("start"), p.path.join("start")).unwrap();

    let stderr = p.refuse(&["A", "1", "--type", "string"]);
    assert!(stderr.contains("resolves outside the project"), "{stderr}");
    assert_eq!(outside.read("start/env.ts"), SCHEMA);
    assert_eq!(p.read(".env"), ENV);
    assert_eq!(p.read(".env.example"), EXAMPLE);
}

#[cfg(unix)]
#[test]
fn a_file_that_is_not_regular_is_refused() {
    let p = TempProject::new("fifo");
    std::fs::remove_file(p.path.join(".env.example")).unwrap();
    std::fs::create_dir(p.path.join(".env.example")).unwrap();
    let stderr = p.refuse(&["A", "1", "--type", "string"]);
    assert!(stderr.contains("is not a regular file"), "{stderr}");
    assert_eq!(p.read(".env"), ENV);
    assert_eq!(p.read("start/env.ts"), SCHEMA);
}

/// The schema cannot be written (its directory is read-only): the env files,
/// whose new contents were staged first, are not changed either.
#[cfg(unix)]
#[test]
fn a_failed_write_changes_no_file() {
    use std::os::unix::fs::PermissionsExt;

    let p = TempProject::new("readonly");
    let start = p.path.join("start");
    std::fs::set_permissions(&start, std::fs::Permissions::from_mode(0o555)).unwrap();
    let output = p.run(&["API_KEY", "s3cret", "--type", "secret"]);
    std::fs::set_permissions(&start, std::fs::Permissions::from_mode(0o755)).unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(stderr.contains("Nothing was changed."), "{stderr}");
    p.assert_untouched();
}
