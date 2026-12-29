//! ream — Rust-native CLI for the Ream framework.
//!
//! Instant startup (<10ms). No Node.js boot penalty.
//! Dispatches to Node.js only for dev/start/build.

mod add;
mod codemods;
mod commands;
mod css;
mod dev;
mod doctor;
mod envadd;
mod envfile;
mod mcp;
mod mobile;
mod opener;
mod scaffold;
mod template;
mod tools;
mod tssource;
mod ui;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "ream",
    version,
    about = "Ream — Rust-powered Node.js framework"
)]
struct Cli {
    /// Force coloured output even when stdout is not a terminal
    #[arg(long, global = true, conflicts_with = "no_ansi")]
    ansi: bool,

    /// Disable coloured output
    #[arg(long, global = true)]
    no_ansi: bool,

    /// Optional: `ream` with no command lists them, as a bare `ream` does.
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum McpAction {
    /// Register @c9up/ream-mcp in the project's .mcp.json
    Install,
    /// Remove the Ream MCP server from .mcp.json
    Uninstall,
    /// Show whether the Ream MCP server is registered
    Status,
}

/// `--no-assets` / `--assets-args`, shared by `dev` and `build`.
#[derive(clap::Args)]
struct AssetsArgs {
    /// Leave the assets command declared in reamrc.ts out of this run
    #[arg(long = "no-assets")]
    no_assets: bool,
    /// An argument appended to the assets command (repeat the flag for several)
    #[arg(long = "assets-args", value_name = "ARG", allow_hyphen_values = true)]
    assets_args: Vec<String>,
}

impl AssetsArgs {
    fn into_flags(self) -> dev::AssetsFlags {
        dev::AssetsFlags {
            disabled: self.no_assets,
            extra_args: self.assets_args,
        }
    }
}

/// `ream test`'s arguments, boxed in [`Commands::Test`] to keep the enum small.
#[derive(clap::Args)]
struct TestArgs {
    /// Suite names to run. Omit to run every declared suite, in order.
    suites: Vec<String>,
    /// Concurrent worker processes
    #[arg(long)]
    threads: Option<usize>,
    /// Comma-separated reporters, e.g. spec,json
    #[arg(long)]
    reporters: Option<String>,
    /// Stop at the first failure
    #[arg(long)]
    bail: bool,
    /// Filter tests by file name (repeat the flag for several)
    #[arg(long = "files", value_name = "FILE")]
    files: Vec<String>,
    /// Filter tests by tag (repeat the flag for several)
    #[arg(long = "tags", value_name = "TAG")]
    tags: Vec<String>,
    /// Filter tests by parent group title (repeat the flag for several)
    #[arg(long = "groups", value_name = "GROUP")]
    groups: Vec<String>,
    /// Filter tests by test title (repeat the flag for several)
    #[arg(long = "tests", value_name = "TITLE")]
    tests: Vec<String>,
    /// Default timeout for every test, in milliseconds
    #[arg(long, value_name = "MS")]
    timeout: Option<u64>,
    /// Default retries for every test
    #[arg(long)]
    retries: Option<u32>,
    /// Run only the tests that failed during the last run
    #[arg(long)]
    failed: bool,
    /// Watch the filesystem and re-run the tests on change
    #[arg(long)]
    watch: bool,
    /// Use polling to detect filesystem changes (with --watch)
    #[arg(long)]
    poll: bool,
    /// Keep the previous output on screen when --watch re-runs
    #[arg(long = "no-clear", action = clap::ArgAction::SetTrue)]
    no_clear: bool,
    /// Collect V8 coverage for the run
    #[arg(long)]
    coverage: bool,
    /// Comma-separated coverage reporters, e.g. text-summary,lcov
    #[arg(long = "coverage-reporters")]
    coverage_reporters: Option<String>,
    /// Directory the coverage reports are written to
    #[arg(long = "coverage-dir")]
    coverage_dir: Option<String>,
    /// Inline JSON thresholds, e.g. {"lines":80,"functions":75}
    #[arg(long = "coverage-thresholds")]
    coverage_thresholds: Option<String>,
    /// Comma-separated globs to measure, overriding the app layout
    #[arg(long = "coverage-include")]
    coverage_include: Option<String>,
    /// Comma-separated globs to leave out of the measurement
    #[arg(long = "coverage-exclude")]
    coverage_exclude: Option<String>,
}

#[derive(Subcommand)]
enum Commands {
    /// Create a new Ream project
    New {
        /// Where to create it: a name, or any path (`apps/api`, `.`); the
        /// package is named after its last directory
        destination: String,
        /// Starting point: api, web, microservice or slim (skips the prompt)
        #[arg(long)]
        template: Option<String>,
        /// Database: postgres or sqlite (skips the prompt)
        #[arg(long)]
        db: Option<String>,
        /// Take the default for anything not passed as a flag — no terminal needed
        #[arg(long, short = 'y')]
        yes: bool,
        /// Package manager that installs the project: pnpm, npm or yarn
        /// (default: the one that launched ream, else pnpm)
        #[arg(long = "pkg", value_name = "NAME")]
        pkg: Option<String>,
        /// Initialise a git repository in the new project
        #[arg(long = "git-init")]
        git_init: bool,
    },

    /// Install a project template by cloning its upstream repo (e.g. kitchen-sink)
    Template {
        /// Template name (e.g. `kitchen-sink`)
        name: String,
        /// Destination directory (default: same as the template name)
        destination: Option<String>,
    },

    /// Install one or more packages and run their configure() hooks
    Add {
        /// Package names (e.g., @c9up/atlas @c9up/warden), then any flags for
        /// their configure() hooks
        #[arg(required = true, allow_hyphen_values = true, value_name = "PACKAGES")]
        args: Vec<String>,
        /// Install as devDependencies
        #[arg(long, short = 'D')]
        dev: bool,
        /// Pass --force to the configure step (overwrites existing config files)
        #[arg(long)]
        force: bool,
        /// Use this package manager (pnpm, npm or yarn) instead of the lockfile's
        #[arg(long = "package-manager", value_name = "NAME")]
        package_manager: Option<String>,
    },

    /// Start development server — swaps a changed module in place behind the hotHook boundaries of package.json, reloads the server otherwise
    Dev {
        /// Keep the previous logs on screen after a change
        #[arg(long = "no-clear", action = clap::ArgAction::SetTrue)]
        no_clear: bool,
        #[command(flatten)]
        assets: AssetsArgs,
    },

    /// Start production server (spawns node)
    Start,

    /// Build TypeScript to dist/
    Build {
        /// Keep the output when TypeScript reports errors, and finish the build
        #[arg(long = "ignore-ts-errors")]
        ignore_ts_errors: bool,
        /// The tsconfig file to compile with (default: tsconfig.json)
        #[arg(long, value_name = "PATH")]
        tsconfig: Option<String>,
        #[command(flatten)]
        assets: AssetsArgs,
    },

    /// Run the test suites declared in reamrc.ts (`tests` block)
    Test(Box<TestArgs>),

    /// Configure a package (auto-setup provider, config, env)
    Configure {
        /// Package name (e.g., @c9up/atlas)
        package: String,
        /// Force overwrite existing files
        #[arg(long)]
        force: bool,
        /// Unknown flags forwarded to the package's configure() hook
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        flags: Vec<String>,
    },

    /// Manage the Ream MCP server registration (.mcp.json)
    Mcp {
        #[command(subcommand)]
        action: McpAction,
    },

    /// Run environment health checks
    Doctor,

    /// Inspect the registered routes, providers, and container bindings
    Inspect,

    /// Generate a fresh APP_KEY and write it into .env
    #[command(name = "generate:key")]
    GenerateKey {
        /// Replace an existing APP_KEY (invalidates cookies, sessions, signed URLs)
        #[arg(long, default_value_t = false)]
        force: bool,
        /// Print a key instead of writing it to .env
        #[arg(long, default_value_t = false)]
        show: bool,
    },

    /// Add a new environment variable to .env, .env.example, and its validation rule to start/env.ts
    #[command(name = "env:add")]
    EnvAdd {
        /// Variable name. Will be converted to screaming snake case
        name: Option<String>,
        /// Variable value
        value: Option<String>,
        /// Type of the variable
        #[arg(long = "type")]
        var_type: Option<String>,
        /// Allowed value for the enum type. Repeat the flag for each value
        #[arg(long = "enum-values")]
        enum_values: Vec<String>,
    },

    /// Build the app's Android APK (or AAB) from reamrc.ts's `mobile` config
    #[command(name = "android:build")]
    AndroidBuild {
        /// A release build, signed with the app's keystore (a debug build otherwise)
        #[arg(long, default_value_t = false)]
        release: bool,
        /// An Android App Bundle for the Play Store instead of an APK (release)
        #[arg(long, default_value_t = false)]
        aab: bool,
    },

    /// Build, install and start the app on an Android device; a debug build
    /// loads its JS from the server this then runs, and reloads on a change
    #[command(name = "android:run")]
    AndroidRun {
        /// A release build, signed with the app's keystore, its JS in the APK
        #[arg(long, default_value_t = false)]
        release: bool,
        /// The device's serial (adb devices); needed when several are attached
        #[arg(long)]
        device: Option<String>,
    },

    /// Bundle, sign and publish the app's JS as an over-the-air update
    /// (@c9up/robledo) for its current native runtime
    #[command(name = "android:publish")]
    AndroidPublish {
        /// The signing key's file, when REAM_UPDATES_KEY is not set (default robledo.key)
        #[arg(long)]
        key: Option<String>,
    },

    /// Generate the Ed25519 key pair over-the-air updates are signed with
    #[command(name = "generate:update-key")]
    GenerateUpdateKey {
        /// Where to write the private key (default robledo.key)
        #[arg(long)]
        out: Option<String>,
        /// Replace an existing key (installed apps then refuse updates until rebuilt)
        #[arg(long, default_value_t = false)]
        force: bool,
    },

    /// Compile a Tailwind stylesheet into the style table orbit reads on a phone
    #[command(name = "css:compile")]
    CssCompile {
        /// The compiled CSS (Tailwind's output)
        input: String,
        /// Where to write the JSON table (stdout otherwise)
        #[arg(long, short)]
        out: Option<String>,
    },

    /// Open an interactive shell with the application booted
    Repl,

    /// Show version info
    Info,

    /// List every command available here — this binary's and the app's own
    List {
        /// Only show the commands in these namespaces (`make`, `db`, …)
        #[arg(value_name = "NAMESPACE")]
        namespaces: Vec<String>,

        /// Emit JSON instead of the grouped table
        #[arg(long)]
        json: bool,
    },

    /// Any other name is dispatched to the app's console kernel.
    ///
    /// This is the app-command dispatch: `ream provision --email x`
    /// runs the app's `provision` command with its flags intact. Without it an
    /// app can only reach its own commands through a hand-written entry, which
    /// is what pushed projects to throwaway `tsx bin/*.ts` scripts.
    #[command(external_subcommand)]
    External(Vec<String>),
}

/// This binary's own commands, read back from the clap definition so `ream list`
/// cannot drift from what `ream --help` accepts.
fn framework_commands() -> Vec<commands::ListEntry> {
    use clap::CommandFactory;

    Cli::command()
        .get_subcommands()
        .filter(|sub| sub.get_name() != "help")
        .map(|sub| {
            let name = sub.get_name().to_string();
            let description = sub
                .get_about()
                .map(|about| about.to_string())
                .unwrap_or_default();
            let (args, flags) = describe_arguments(sub);
            commands::ListEntry {
                metadata: serde_json::json!({
                    "commandName": name,
                    "namespace": name.split_once(':').map(|(namespace, _)| namespace),
                    "description": description,
                    "aliases": Vec::<String>::new(),
                    "options": {},
                    "args": args,
                    "flags": flags,
                }),
                name,
                description,
            }
        })
        .collect()
}

/// A clap subcommand's arguments, in the shape the TS kernel publishes.
///
/// Without this the binary's own commands would appear in `ream list --json`
/// with no arguments at all, which reads as "this command takes none" — a
/// consumer building completions from the listing would be wrong about every
/// native command.
fn describe_arguments(sub: &clap::Command) -> (Vec<serde_json::Value>, Vec<serde_json::Value>) {
    use clap::ArgAction;

    let mut args = Vec::new();
    let mut flags = Vec::new();

    for arg in sub.get_arguments() {
        let id = arg.get_id().as_str();
        let description = arg
            .get_help()
            .map(|help| help.to_string())
            .unwrap_or_default();

        if arg.is_positional() {
            args.push(serde_json::json!({
                "type": if matches!(arg.get_action(), ArgAction::Append) { "spread" } else { "string" },
                "propertyName": id,
                "argumentName": id,
                "description": description,
                "required": arg.is_required_set(),
            }));
        } else {
            flags.push(serde_json::json!({
                "type": match arg.get_action() {
                    ArgAction::SetTrue | ArgAction::SetFalse => "boolean",
                    ArgAction::Append => "array",
                    ArgAction::Count => "number",
                    _ => "string",
                },
                "propertyName": id,
                "flagName": arg.get_long().unwrap_or(id),
                "description": description,
                "alias": arg.get_short().map(|short| short.to_string()).into_iter().collect::<Vec<_>>(),
                "required": arg.is_required_set(),
            }));
        }
    }

    (args, flags)
}

/// The name clap matched, for the commands an application may redefine.
///
/// Only commands that run the project anyway (they boot it, compile it or
/// start its server), so a redefinition executes nothing the user did not ask
/// for. NAMED DEVIATION: upstream lets an application shadow any command,
/// because its console is the project's own file (`node ace`); this binary is
/// typed in any directory, a freshly cloned one included. So `doctor` and
/// `info` stay inert, `generate:key` (which writes the secret) cannot be
/// captured by a file in `commands/`, and `new`/`template` run outside a
/// project.
fn native_command_name(command: &Commands) -> Option<&'static str> {
    match command {
        Commands::Dev { .. } => Some("dev"),
        Commands::Start => Some("start"),
        Commands::Build { .. } => Some("build"),
        Commands::Test(_) => Some("test"),
        Commands::Inspect => Some("inspect"),
        Commands::Repl => Some("repl"),
        // The console kernel ships its own `list`, which is not what this means:
        // the scan only sees a `commandName` literal under `commands/`, so this
        // forwards only when the APPLICATION wrote one, and then it wins like
        // any other redefined command.
        Commands::List { .. } => Some("list"),
        _ => None,
    }
}

/// Is this a bare `--help` / `-h` / `help`, with no command after it?
///
/// clap answers `--help` from its own definition, which knows only the commands
/// written in this binary. Every command an application puts in `commands/`,
/// and every one a package registers, is therefore invisible there while
/// `ream list` shows them all — the same question answered two ways.
///
/// Console does not split them: its `help` flag is documented as "Display help
/// for the given command. WHEN NO COMMAND IS GIVEN DISPLAY HELP FOR THE LIST
/// COMMAND". So a bare help is the list, and `--help` after a command keeps
/// clap's per-command page, which is what "for the given command" means. That
/// list is this binary's own: reading the app's runs its code (see `run_list`).
fn is_bare_help(args: &[String]) -> bool {
    let mut saw_help = false;
    for arg in args {
        match arg.as_str() {
            "--help" | "-h" | "help" => saw_help = true,
            // A global switch may sit beside it; anything else is the command
            // whose own help was asked for.
            "--no-ansi" | "--ansi" => {}
            _ => return false,
        }
    }
    saw_help
}

fn main() {
    // Rust ignores SIGPIPE, so a reader that stops early (`ream info | head -1`)
    // turns the next print into a panic. Restoring the default ends the process
    // quietly instead, as any other command-line tool does.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    // Before `Cli::parse()`, which would answer `--help` itself and exit.
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if is_bare_help(&argv) {
        if argv.iter().any(|a| a == "--no-ansi") {
            unsafe { std::env::set_var("NO_COLOR", "1") };
        }
        // `run_list` prints its own usage line; clap's would be a second one
        // saying the same thing in a different shape.
        if let Err(err) = commands::run_list(&framework_commands(), false, &[], false) {
            ui::error(&err);
            std::process::exit(1);
        }
        return;
    }

    let cli = Cli::parse();

    // The console's global colour switches. Exported so the Node side (which renders
    // most of the output) sees the same decision as this binary.
    if cli.no_ansi {
        unsafe { std::env::set_var("NO_COLOR", "1") };
        unsafe { std::env::remove_var("FORCE_COLOR") };
    } else if cli.ansi {
        unsafe { std::env::set_var("FORCE_COLOR", "1") };
        unsafe { std::env::remove_var("NO_COLOR") };
    }

    // No subcommand: a bare `ream` is the help listing, which runs nothing
    // from the project it is typed in.
    let Some(command) = cli.command else {
        if let Err(err) = commands::run_list(&framework_commands(), false, &[], false) {
            ui::error(&err);
            std::process::exit(1);
        }
        return;
    };

    // The console resolves every command through one registry, so an application can
    // define its own `build` or `test`. Clap matched a native command by name;
    // if the app declares that same name, the app wins and the original argv is
    // forwarded untouched.
    if let Some(name) = native_command_name(&command) {
        if commands::app_declares_command(name) {
            let argv: Vec<String> = std::env::args().skip(1).collect();
            if let Err(e) = commands::run_console(&argv) {
                ui::error(&e);
                std::process::exit(1);
            }
            return;
        }
    }

    let result = match command {
        Commands::New {
            destination,
            template,
            db,
            yes,
            pkg,
            git_init,
        } => scaffold::run(
            &destination,
            &scaffold::NewOptions {
                template: template.as_deref(),
                database: db.as_deref(),
                yes,
                package_manager: pkg.as_deref(),
                git_init,
            },
        ),
        Commands::Template { name, destination } => template::run(&name, destination.as_deref()),
        Commands::Add {
            args,
            dev,
            force,
            package_manager,
        } => add::split_add_args(&args, dev, force, package_manager)
            .and_then(|request| add::run(&request)),
        Commands::Dev { no_clear, assets } => commands::run_dev(!no_clear, &assets.into_flags()),
        Commands::Start => commands::run_start(),
        Commands::Build {
            ignore_ts_errors,
            tsconfig,
            assets,
        } => commands::run_build(&commands::BuildOptions {
            ignore_ts_errors,
            tsconfig: tsconfig.as_deref(),
            assets: assets.into_flags(),
        }),
        Commands::Test(args) => {
            let TestArgs {
                suites,
                threads,
                reporters,
                bail,
                files,
                tags,
                groups,
                tests,
                timeout,
                retries,
                failed,
                watch,
                poll,
                no_clear,
                coverage,
                coverage_reporters,
                coverage_dir,
                coverage_thresholds,
                coverage_include,
                coverage_exclude,
            } = *args;
            commands::run_tests(
                &commands::TestFlags {
                    suites: &suites,
                    threads,
                    reporters: reporters.as_deref(),
                    bail,
                    files: &files,
                    tags: &tags,
                    groups: &groups,
                    tests: &tests,
                    timeout,
                    retries,
                    failed,
                    watch,
                    poll,
                    no_clear,
                },
                commands::CoverageFlags {
                    enabled: coverage,
                    reporters: coverage_reporters.as_deref(),
                    dir: coverage_dir.as_deref(),
                    thresholds: coverage_thresholds.as_deref(),
                    include: coverage_include.as_deref(),
                    exclude: coverage_exclude.as_deref(),
                },
            )
        }
        Commands::Configure {
            package,
            force,
            flags,
        } => {
            add::parse_flag_pairs(&flags).and_then(|pairs| {
                match codemods::configure_with_flags(&package, force, &pairs)? {
                    codemods::ConfigureOutcome::Configured => Ok(()),
                    codemods::ConfigureOutcome::NoHook => {
                        let installed = std::env::current_dir()
                            .is_ok_and(|dir| codemods::is_installed(&package, &dir));
                        if installed {
                            println!(
                        "\n  {} is installed and has no configure() hook: nothing to configure.\n",
                        package
                    );
                            Ok(())
                        } else {
                            Err(format!(
                                "Package '{0}' is not installed.\n  Install it first: pnpm add {0}",
                                package
                            ))
                        }
                    }
                }
            })
        }
        Commands::Mcp { action } => match action {
            McpAction::Install => mcp::install(),
            McpAction::Uninstall => mcp::uninstall(),
            McpAction::Status => mcp::status(),
        },
        Commands::Doctor => doctor::run(),
        Commands::Inspect => commands::run_inspect(),

        Commands::GenerateKey { force, show } => commands::run_generate_key(force, show),
        Commands::EnvAdd {
            name,
            value,
            var_type,
            enum_values,
        } => envadd::run(envadd::EnvAddArgs {
            name,
            value,
            var_type,
            enum_values,
        }),
        Commands::AndroidBuild { release, aab } => mobile::run_build(release || aab, aab),
        Commands::AndroidRun { release, device } => {
            mobile::run_on_device(release, device.as_deref())
        }
        Commands::AndroidPublish { key } => mobile::run_publish(key.as_deref()),
        Commands::GenerateUpdateKey { out, force } => {
            mobile::run_generate_update_key(out.as_deref(), force)
        }
        Commands::CssCompile { input, out } => css::run_compile(&input, out.as_deref()),
        Commands::Repl => commands::run_repl(),
        Commands::Info => commands::info(),
        Commands::List { namespaces, json } => {
            commands::run_list(&framework_commands(), json, &namespaces, true)
        }
        Commands::External(argv) => commands::run_console(&argv),
    };

    if let Err(e) = result {
        // A badge rather than a level label: this is the last thing the
        // process says, and it has to be findable in a scrolled terminal.
        eprintln!("{}", ui::error_badge(&e.to_string()));
        std::process::exit(1);
    }
}

#[cfg(test)]
mod help_tests {
    use super::is_bare_help;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn a_bare_help_is_the_list() {
        // Console documents its help flag as "when no command is given display
        // help for the list command", and the list is the only place an app's
        // own commands appear.
        assert!(is_bare_help(&args(&["--help"])));
        assert!(is_bare_help(&args(&["-h"])));
        assert!(is_bare_help(&args(&["help"])));
        // A global switch may sit beside it.
        assert!(is_bare_help(&args(&["--no-ansi", "--help"])));
    }

    #[test]
    fn help_for_a_given_command_stays_claps_page() {
        // "for the given command" is the other half of the same sentence: the
        // per-command page is complete and belongs to clap.
        assert!(!is_bare_help(&args(&["make:controller", "--help"])));
        assert!(!is_bare_help(&args(&["help", "make:controller"])));
        assert!(!is_bare_help(&args(&["--help", "dev"])));
    }

    #[test]
    fn no_arguments_at_all_is_not_help() {
        // A bare `ream` reaches the same inert listing through clap (no
        // subcommand); `list` is the explicit request that merges the app's.
        assert!(!is_bare_help(&args(&[])));
        assert!(!is_bare_help(&args(&["list"])));
    }
}

#[cfg(test)]
mod dispatch_tests {
    use super::{Cli, Commands};
    use clap::Parser;

    fn command_for(argv: &[&str]) -> Commands {
        let mut full = vec!["ream"];
        full.extend_from_slice(argv);
        Cli::parse_from(full)
            .command
            .expect("a command was given, so one must parse")
    }

    #[test]
    fn test_takes_the_console_filters_repeated() {
        // `ream test --files=a.ts --files b.ts --tests "x, y"` was refused as
        // an unexpected argument.
        match command_for(&[
            "test",
            "functional",
            "--files=tests/a.test.ts",
            "--files",
            "tests/b.test.ts",
            "--tests",
            "x, y",
            "--tags=@slow",
            "--groups",
            "Users",
            "--timeout=2000",
            "--retries",
            "1",
            "--failed",
            "--watch",
            "--poll",
            "--no-clear",
        ]) {
            Commands::Test(args) => {
                let super::TestArgs {
                    suites,
                    files,
                    tests,
                    tags,
                    groups,
                    timeout,
                    retries,
                    failed,
                    watch,
                    poll,
                    no_clear,
                    ..
                } = *args;
                assert_eq!(suites, ["functional"]);
                assert_eq!(files, ["tests/a.test.ts", "tests/b.test.ts"]);
                assert_eq!(tests, ["x, y"]);
                assert_eq!(tags, ["@slow"]);
                assert_eq!(groups, ["Users"]);
                assert_eq!(timeout, Some(2000));
                assert_eq!(retries, Some(1));
                assert!(failed && watch && poll && no_clear);
            }
            _ => panic!("`test` must parse as the native test command"),
        }
    }

    #[test]
    fn dev_and_build_take_the_assets_switches() {
        match command_for(&["dev", "--no-assets", "--assets-args", "--host"]) {
            Commands::Dev { assets, .. } => {
                let flags = assets.into_flags();
                assert!(flags.disabled);
                assert_eq!(flags.extra_args, ["--host"]);
            }
            _ => panic!("`dev` must parse as the native dev command"),
        }
        match command_for(&[
            "build",
            "--assets-args",
            "--debug",
            "--assets-args=--base=/public",
        ]) {
            Commands::Build { assets, .. } => {
                let flags = assets.into_flags();
                assert!(!flags.disabled);
                assert_eq!(flags.extra_args, ["--debug", "--base=/public"]);
            }
            _ => panic!("`build` must parse as the native build command"),
        }
    }

    #[test]
    fn a_generator_is_the_applications_to_answer() {
        // The `make:` commands live in `@c9up/ream`, not here: rendering a stub
        // means evaluating `{{#if resourceful}}`, and there is one engine for
        // that. What this binary owes them is the forward — which it does by
        // not defining them, so clap hands the whole argv to the console.
        for argv in [
            vec!["make:controller", "billing", "Invoice"],
            vec!["make:module", "billing", "Invoice", "--force"],
            vec!["eject", "make/controller.stub"],
        ] {
            match command_for(&argv) {
                Commands::External(forwarded) => {
                    assert_eq!(forwarded, argv, "argv must reach the console intact");
                }
                _ => panic!("{argv:?} should have been forwarded to the console"),
            }
        }
    }

    #[test]
    fn env_add_takes_every_enum_value_flag() {
        match command_for(&[
            "env:add",
            "log level",
            "info",
            "--type=enum",
            "--enum-values",
            "debug",
            "--enum-values=info",
        ]) {
            Commands::EnvAdd {
                name,
                value,
                var_type,
                enum_values,
            } => {
                assert_eq!(name.as_deref(), Some("log level"));
                assert_eq!(value.as_deref(), Some("info"));
                assert_eq!(var_type.as_deref(), Some("enum"));
                assert_eq!(enum_values, ["debug", "info"]);
            }
            _ => panic!("`env:add` must parse as the native command"),
        }
    }
}
