//! Scaffold — create a new Ream project (pure Rust, no Node.js needed for generation).

use dialoguer::Select;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// What `ream new` was told on the command line.
///
/// A flag skips its prompt, and `--yes` takes the default for whatever is left,
/// so the command runs with no terminal at all — CI, a container, a script.
/// Without this the two `Select` prompts abort on a raw dialoguer I/O error.
#[derive(Default)]
pub struct NewOptions<'a> {
    pub template: Option<&'a str>,
    pub database: Option<&'a str>,
    pub yes: bool,
    /// `--pkg`: the package manager that installs the project.
    pub package_manager: Option<&'a str>,
    /// `--git-init`: start a repository in the new project.
    pub git_init: bool,
}

const PACKAGE_MANAGERS: [&str; 3] = ["pnpm", "npm", "yarn"];

/// The package manager that launched this process (`pnpm dlx`, `npx`,
/// `yarn dlx`), read from the user agent it exports, as upstream's creator
/// does. NAMED DEVIATION: without one — `ream` run directly — pnpm rather than
/// npm, since the scaffold approves `@swc/core`'s build for pnpm and the
/// documentation installs with it.
fn launching_package_manager(user_agent: Option<&str>) -> &'static str {
    let launcher = user_agent
        .and_then(|agent| agent.split('/').next())
        .unwrap_or("");
    PACKAGE_MANAGERS
        .iter()
        .find(|pm| **pm == launcher)
        .copied()
        .unwrap_or("pnpm")
}

/// The package name a destination gives: its last component, which must be
/// a valid name on its own.
fn project_name(target: &Path) -> Result<String, String> {
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("Cannot name a project after '{}'", target.display()))?;
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!(
            "Project name '{name}' (the destination's last directory) must be alphanumeric with hyphens/underscores only"
        ));
    }
    Ok(name.to_string())
}

/// Whether `target` is already there as an empty directory the project may
/// fill. A file, a symbolic link or a directory with anything in it is refused.
fn existing_empty_dir(target: &Path, shown: &str) -> Result<bool, String> {
    match fs::symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_symlink() => Err(format!(
            "'{shown}' is a symbolic link — refusing to scaffold through it"
        )),
        Ok(meta) if meta.is_dir() => {
            let mut entries =
                fs::read_dir(target).map_err(|e| format!("Failed to read '{shown}': {e}"))?;
            if entries.next().is_some() {
                Err(format!("'{shown}' already exists and is not empty"))
            } else {
                Ok(true)
            }
        }
        Ok(_) => Err(format!("'{shown}' already exists")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("Failed to inspect '{shown}': {e}")),
    }
}

/// Take the empty directory `ream new` decided to fill, once the prompts are
/// answered, and return its canonical path.
///
/// `existing_empty_dir` ran before the prompts, and whoever can write where
/// `target` lives had the whole prompt window: to swap it for a link, or to
/// drop an `.npmrc` / `.pnpmfile.cjs` into it that the install then honours
/// and runs. So it is checked again here, after the prompts, and on Unix it
/// must also belong to the user running ream and not be writable by every
/// user: a directory only its owner can write to cannot be filled behind
/// ream's back between this check and the install.
fn claim_reused_dir(target: &Path, shown: &str) -> Result<PathBuf, String> {
    if !existing_empty_dir(target, shown)? {
        return Err(format!(
            "'{shown}' disappeared while the prompts were open — refusing to scaffold"
        ));
    }
    let canonical = fs::canonicalize(target)
        .map_err(|e| format!("Failed to canonicalize project root '{shown}': {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(&canonical)
            .map_err(|e| format!("Failed to inspect '{shown}': {e}"))?;
        // SAFETY: geteuid takes no argument and cannot fail.
        let uid = unsafe { libc::geteuid() };
        if meta.uid() != uid {
            return Err(format!(
                "'{shown}' belongs to another user (uid {}) — refusing to scaffold and install into a directory someone else controls",
                meta.uid()
            ));
        }
        if meta.mode() & 0o002 != 0 {
            return Err(format!(
                "'{shown}' is writable by every user — refusing to scaffold and install into it; `chmod o-w` it first"
            ));
        }
    }
    Ok(canonical)
}

/// `ream new <destination>`: any path, as upstream's creator takes one —
/// `apps/api` in a monorepo, `.` for the directory you stand in. The package
/// is named after its last component.
pub fn run(destination: &str, options: &NewOptions<'_>) -> Result<(), String> {
    let cwd =
        std::env::current_dir().map_err(|e| format!("Failed to read current directory: {e}"))?;
    let target = cwd.join(destination);
    let reuse = existing_empty_dir(&target, destination)?;
    // `.` and `..` have no last component until resolved, and they exist.
    let name = if reuse {
        project_name(
            &fs::canonicalize(&target)
                .map_err(|e| format!("Failed to resolve '{destination}': {e}"))?,
        )?
    } else {
        project_name(&target)?
    };
    let name = name.as_str();

    println!("\n  \x1b[1mCreating Ream project: {}\x1b[0m\n", name);

    const TEMPLATES: [&str; 4] = ["api", "web", "microservice", "slim"];
    const DATABASES: [&str; 2] = ["postgres", "sqlite"];
    // Every flag is checked before any prompt: a bad value is an error in the
    // command line, and must be reported as one whether or not there is a
    // terminal to prompt on.
    validate("template", &TEMPLATES, options.template)?;
    validate("db", &DATABASES, options.database)?;
    validate("pkg", &PACKAGE_MANAGERS, options.package_manager)?;
    let package_manager = options.package_manager.unwrap_or_else(|| {
        launching_package_manager(std::env::var("npm_config_user_agent").ok().as_deref())
    });

    let template = choose("template", &TEMPLATES, options.template, options.yes)?;
    let database = choose("db", &DATABASES, options.database, options.yes)?;

    let (template, database) = (template.as_str(), database.as_str());
    println!(
        "\n  Scaffolding {} (template={}, database={})...\n",
        name, template, database
    );

    // Create project structure, then resolve the project root once against
    // the actual filesystem so every subsequent write_file() call is anchored
    // to the same canonical path — independent of the caller's CWD.
    //
    // A new project directory: the parents are the user's path and are
    // created as needed, and the directory itself atomically — `create_dir`
    // (NOT `_all`) fails with `EEXIST` if anything already exists at `target`,
    // file, dir OR symlink, so nothing planted in the prompt window survives.
    //
    // An empty directory the user named is filled in place, as upstream's
    // creator does. There is no atomic step for that one: it existed before
    // the prompts, so `claim_reused_dir` checks it again after them (still
    // empty, still not a link, the user's own and not writable by everyone).
    let root_canon = if reuse {
        claim_reused_dir(&target, destination)?
    } else {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create '{}': {}", parent.display(), e))?;
        }
        fs::create_dir(&target)
            .map_err(|e| format!("Failed to create '{}': {}", destination, e))?;
        fs::canonicalize(&target).map_err(|e| {
            format!(
                "Failed to canonicalize project root '{}': {}",
                destination, e
            )
        })?
    };
    let root = root_canon.as_path();

    // Common files
    write_file(root, "package.json", &package_json(name, template))?;
    write_file(root, "tsconfig.json", &tsconfig())?;
    write_file(root, ".swcrc", &swcrc())?;
    let env = env_file(name, database);
    // It holds the APP_KEY just minted and the database password.
    write_secret_file(root, ".env", &env)?;
    // Committed (`.gitignore` keeps every other env file out): what a
    // teammate who clones the project copies to `.env`, with every variable
    // and none of the secrets.
    write_file(root, ".env.example", &env_example(&env))?;
    // The environment's TYPES come from `start/env.ts` — `Env.create` returns a
    // typed accessor, so `env.get('PORT')` is a number without a second
    // hand-maintained declaration to keep in step with the schema.
    //
    // The microservice template runs a standalone entry with no rc file and no
    // Ignitor, so nothing there would import it.
    if template != "microservice" {
        write_file(root, "start/env.ts", &start_env(database))?;
    }
    write_file(root, ".gitignore", GITIGNORE)?;
    // pnpm's own settings file; the other managers neither read nor need it.
    if package_manager == "pnpm" {
        write_file(root, "pnpm-workspace.yaml", PNPM_WORKSPACE)?;
    }
    write_file(root, "reamrc.ts", &reamrc(template))?;
    // Console entry. The microservice template runs a standalone bin/server.ts
    // with no Ignitor or rc file, so it has no console kernel to reach.
    if template != "microservice" {
        write_file(root, "bin/console.ts", CONSOLE_ENTRY)?;
    }

    // Template-specific files
    match template {
        "api" => write_api_template(root, name)?,
        "web" => write_web_template(root, name)?,
        "slim" => write_slim_template(root, name)?,
        "microservice" => write_microservice_template(root, name)?,
        _ => write_slim_template(root, name)?,
    }

    // Before the install, as upstream orders it: the repository then exists
    // even when the install fails.
    if options.git_init {
        let status = crate::tools::command("git")
            .arg("init")
            .current_dir(root)
            .status()
            .map_err(|e| format!("Could not run git ({e}) — '{destination}' was written."))?;
        if !status.success() {
            return Err(format!(
                "git init failed ({status}) — '{destination}' was written but is not a repository."
            ));
        }
    }

    println!("  Installing dependencies with {package_manager}...\n");
    let status = crate::tools::command(package_manager)
        .arg("install")
        .current_dir(root)
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .status();

    // A project whose dependencies did not install is not a project that is
    // ready, so this is the command failing — not a warning followed by
    // "Done!" and an exit code of 0 that a script would read as success.
    match status {
        Ok(s) if s.success() => {}
        Ok(s) => {
            return Err(format!(
                "{pm} install failed ({}) — '{}' was written but its dependencies are not installed. Fix the error above, then run `{pm} install` in it.",
                s, destination, pm = package_manager
            ))
        }
        Err(e) => {
            return Err(format!(
                "Could not run {pm} ({}) — '{}' was written but its dependencies are not installed. Install {pm}, then run `{pm} install` in it.",
                e, destination, pm = package_manager
            ))
        }
    }

    println!("\n  \x1b[32mDone!\x1b[0m Next steps:\n");
    if root != cwd.as_path() {
        println!("    cd {}", destination);
    }
    println!("    ream dev\n");

    Ok(())
}

/// The mode a scaffolded file is created with, before the umask.
const SHARED_MODE: u32 = 0o666;

/// The mode of a file holding a secret: its owner only, whatever the umask.
///
/// NAMED DEVIATION (better than upstream) — AdonisJS writes `.env` with the
/// umask default, readable by every local account. That file holds the key
/// signing every cookie, session and CSRF token, on development hosts, shared
/// CI runners and container images alike.
const SECRET_MODE: u32 = 0o600;

fn write_file(root: &Path, path: &str, content: &str) -> Result<(), String> {
    write_file_with_mode(root, path, content, SHARED_MODE)
}

/// `write_file` for a file holding secrets, created `0600`.
fn write_secret_file(root: &Path, path: &str, content: &str) -> Result<(), String> {
    write_file_with_mode(root, path, content, SECRET_MODE)
}

fn write_file_with_mode(root: &Path, path: &str, content: &str, mode: u32) -> Result<(), String> {
    // A NUL byte would make the OS see a different path than the one checked
    // here; std refuses it at the syscall, but only after the directories on
    // the way were made.
    if path.contains('\0') {
        return Err(format!("Refusing a path with a NUL byte: {:?}", path));
    }
    // Reject paths that would escape `root` syntactically: `..` segments,
    // an absolute root (`/foo` on Unix, `\foo` on Windows), or a Windows
    // drive prefix (`C:\foo`). `..` is refused rather than resolved, even
    // when it climbs back inside. `Path::join` silently discards `root` when
    // the right-hand side is absolute, so this check is the only thing
    // standing between a future caller passing user-controlled `path`
    // and an arbitrary write — defense-in-depth, even though every
    // current call site uses a hardcoded literal.
    use std::path::Component;
    let mut segments = Vec::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(segment) => segments.push(segment),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("Refusing to write outside project root: {}", path));
            }
        }
    }
    let Some((leaf, dirs)) = segments.split_last() else {
        return Err(format!("Refusing to write to an empty path: {:?}", path));
    };
    // The directories are walked one at a time from `root`, which the caller
    // canonicalised once at the top of `run`. Each is either a real directory
    // already or created here with `create_dir`, which never follows a link:
    // a symlink on the way is refused before anything is made past it.
    // `create_dir_all` followed the link and built the missing directories
    // on the far side before any realpath check could object.
    let mut dir = root.to_path_buf();
    for segment in dirs {
        dir.push(segment);
        match fs::symlink_metadata(&dir) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "Refusing to write outside project root (symlink): {}",
                    path
                ));
            }
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(format!(
                    "Failed to create {}: {} is not a directory",
                    path,
                    dir.display()
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&dir)
                    .map_err(|e| format!("Failed to create {}: {}", dir.display(), e))?;
            }
            Err(e) => return Err(format!("Failed to inspect {}: {}", dir.display(), e)),
        }
    }
    // The realpath of the parent, once the walk is done: a directory swapped
    // for a link between the walk and here still cannot take the write out.
    let canon_parent = fs::canonicalize(&dir)
        .map_err(|e| format!("Failed to canonicalize {}: {}", dir.display(), e))?;
    if !canon_parent.starts_with(root) {
        return Err(format!(
            "Refusing to write outside project root (symlink): {}",
            path
        ));
    }
    let full = dir.join(leaf);
    // Symlink-leaf check: `fs::symlink_metadata` does not follow symlinks,
    // so an existing leaf symlink is detected here regardless of whether
    // its target is inside or outside the project root. Kept for the
    // friendlier error message; the `create_new` open below is the
    // syscall-level guarantee against any pre-existing entry.
    if let Ok(meta) = fs::symlink_metadata(&full) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "Refusing to write through a leaf symlink: {}",
                path
            ));
        }
    }
    // O_EXCL via `create_new(true)`: the kernel atomically refuses any
    // pre-existing entry at `full` — including hardlinks, regular files
    // planted in a TOCTOU window, and (redundantly) symlinks. Closes the
    // race between the leaf check above and the actual write.
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    // The mode is applied by the kernel at creation, so the file is never
    // readable by others, not even for the time a chmod would take.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut f = options
        .open(&full)
        .map_err(|e| format!("Failed to create {}: {}", path, e))?;
    f.write_all(content.as_bytes())
        .map_err(|e| format!("Failed to write {}: {}", path, e))?;
    println!("  \x1b[32mcreated\x1b[0m {}/{}", root.display(), path);
    Ok(())
}

/// The console entry — where the app's commands are booted from.
///
/// `ream <command>` dispatches here, so a project has a working command line
/// from the first commit instead of growing throwaway `tsx bin/*.ts` scripts.
/// Commands live in `commands/` and are discovered automatically; generate one
/// with `ream make:command <name>`.
const CONSOLE_ENTRY: &str = r##"import { Ignitor, prettyPrintError } from '@c9up/ream'

const APP_ROOT = new URL('../', import.meta.url)

const IMPORTER = (filePath: string) =>
  filePath.startsWith('./') || filePath.startsWith('../')
    ? import(new URL(filePath, APP_ROOT).href)
    : import(filePath)

new Ignitor(APP_ROOT, { importer: IMPORTER })
  .tap((app) => {
    // Validates the environment against start/env.ts before anything boots, so
    // a missing APP_KEY stops the app here rather than on the first response
    // that tries to sign a cookie.
    app.booting(async () => {
      await import('#start/env.js')
    })
  })
  .useRcFile((await import('../reamrc.js')).default)
  .console()
  .handle(process.argv.slice(2))
  .catch((err) => {
    prettyPrintError(err)
    process.exit(1)
  })
"##;

/// What a scaffolded app declares, one caret per package.
///
/// On 0.x a caret stays under the next MINOR, so a pin is not a floor that
/// keeps working — it is a ceiling. `^0.1.27` could not reach @c9up/ream once
/// it published 0.2.0, and `^0.2.0` could not reach @c9up/atlas once it
/// published 0.3.0: `ream new` went on scaffolding apps against the line before
/// the one being maintained, with none of its fixes, and nothing said so. The
/// comment here already named that failure; the table under it was left to walk
/// into it.
///
/// `scripts/check-scaffold-pins.sh` compares every entry against the registry
/// and fails the publish, because a list that has to be remembered is a list
/// that goes stale.
const BASE_DEPS: &[(&str, &str)] = &[
    // 0.2.16 is the floor, not a preference: `config/session.ts` in the web
    // template imports `@c9up/ream/session/config`, and the container cannot
    // build the body-parser or session middleware from a lazy import before it.
    ("@c9up/ream", "^0.2.16"),
    // No `reflect-metadata`: `@c9up/ream` depends on it and loads it at the top
    // of its entry, and neither the generated files nor the CLI's own scripts
    // import it from the project.
];

/// Everything but `slim`, which stays at the framework alone.
const APP_DEPS: &[(&str, &str)] = &[
    ("@c9up/atlas", "^0.3.11"),
    ("@c9up/rune", "^0.2.0"),
    ("@c9up/warden", "^0.2.0"),
    ("@c9up/spectrum", "^0.1.12"),
];

/// What every template serving HTTP from the rc file mounts: the protective
/// headers, the shield, CORS and the rate limit.
///
/// 0.1.29 is the floor, not a preference: the kernels mount
/// `@c9up/blackhole/server_middleware`, which does not exist before 0.1.24,
/// and the releases between leave fixed security defects in place.
const HTTP_DEPS: &[(&str, &str)] = &[("@c9up/blackhole", "^0.1.29")];

/// The full web stack on top: HTML templating, events, signing, and
/// date/recurrence.
const WEB_DEPS: &[(&str, &str)] = &[
    ("@c9up/inker", "^0.1.15"),
    ("@c9up/echo", "^0.2.0"),
    ("@c9up/sigil", "^0.1.13"),
    ("@c9up/chronos", "^0.1.12"),
];

/// Development dependencies every template gets.
///
/// `tsx` used to be here and is not any more: `ream dev` refuses it on purpose
/// — esbuild cannot emit `design:paramtypes`, so a project that ran its own
/// entry through tsx got a container where every injected dependency resolved
/// to `undefined`. Shipping the tool in the manifest invited exactly that.
///
/// The runner is helix, which is what `ream test` drives; `vitest` was here
/// while the two scripts said different things about what runs the tests.
const DEV_DEPS: &[(&str, &str)] = &[
    ("@c9up/helix", "^0.2.8"),
    // `tsconfig.app.json` declares `types: ["node"]`, so the app has to carry
    // the package that satisfies it — without this, a fresh project fails
    // typechecking before it compiles a line of its own code.
    ("@types/node", "^24"),
    ("@swc-node/register", "^1"),
    ("typescript", "^5.7"),
];

/// The range a scaffolded app declares for its own `@c9up/ream-cli`: the
/// release line of the binary that wrote it, `^MAJOR.MINOR.0`. Not the exact
/// version: until a release is published the registry does not have it, and
/// the install of a project written by that release (its CI, its publish
/// run) would fail on its own CLI. The line resolves to the newest published
/// release in it, which is this one as soon as it ships.
const CLI_RANGE: &str = concat!(
    "^",
    env!("CARGO_PKG_VERSION_MAJOR"),
    ".",
    env!("CARGO_PKG_VERSION_MINOR"),
    ".0"
);

/// Plus the bridge, for a template whose app the suites boot.
const APP_DEV_DEPS: &[(&str, &str)] = &[("@c9up/helix-plugin-ream", "^0.1.6")];

fn package_json(name: &str, template: &str) -> String {
    let quoted = |(pkg, range): &(&str, &str)| format!(r#""{pkg}": "{range}""#);
    let mut deps: Vec<String> = BASE_DEPS.iter().map(quoted).collect();
    if template != "slim" {
        deps.extend(APP_DEPS.iter().map(quoted));
    }
    if boots_its_app(template) {
        deps.extend(HTTP_DEPS.iter().map(quoted));
    }
    if template == "web" {
        deps.extend(WEB_DEPS.iter().map(quoted));
    }

    let mut dev_deps: Vec<String> = DEV_DEPS.iter().map(quoted).collect();
    // The scripts below call `ream`, so the project carries the CLI that wrote
    // it. Without it they lean on a global binary a CI runner does not have,
    // and `npx ream` fetches an unrelated npm package called `ream`.
    dev_deps.push(quoted(&("@c9up/ream-cli", CLI_RANGE)));
    if boots_its_app(template) {
        dev_deps.extend(APP_DEV_DEPS.iter().map(quoted));
    }
    dev_deps.sort();

    // `ream test` reads the suites out of the rc file; a template with no rc
    // file to read them from runs helix directly.
    let test_script = if boots_its_app(template) {
        "ream test"
    } else {
        "helix test"
    };

    // What may be swapped in the running process instead of restarting it.
    //
    // ENTRY MODULES ONLY, each reached by a DYNAMIC import. A boundary is
    // where the loader stops walking up, but only for the modules that import
    // it with `import()`: they will ask for it again. A module that imports a
    // boundary statically bound the old one at boot and never asks again, so
    // the change goes on up through it, to a dynamically imported boundary
    // above (swap) or to the entry (full restart). A controller the route file
    // imports statically therefore restarts the server on every save. A
    // service a controller imports needs no glob: it is swapped with the
    // controller on the way up.
    //
    // The key is `hotHook`, as upstream names it: an application moving over
    // from AdonisJS keeps the block it already has.
    let boundaries = if boots_its_app(template) {
        "\n  \"hotHook\": {\n    \"boundaries\": [\n      \"./app/controllers/**/*.ts\",\n      \"./app/middleware/*.ts\",\n      \"./app/modules/*/controllers/*.ts\",\n      \"./app/modules/*/middleware/*.ts\"\n    ]\n  },"
    } else {
        ""
    };

    let imports = "    \"#app/WILDCARD\": \"./app/WILDCARD\",\n    \"#modules/WILDCARD\": \"./app/modules/WILDCARD\",\n    \"#middleware/WILDCARD\": \"./app/middleware/WILDCARD\",\n    \"#exceptions/WILDCARD\": \"./app/exceptions/WILDCARD\",\n    \"#config/WILDCARD\": \"./config/WILDCARD\",\n    \"#providers/WILDCARD\": \"./providers/WILDCARD\",\n    \"#start/WILDCARD\": \"./start/WILDCARD\"".replace("WILDCARD", "*");

    format!("{{\n  \"name\": \"{}\",\n  \"version\": \"0.1.0\",\n  \"private\": true,\n  \"type\": \"module\",{}\n  \"imports\": {{\n{}\n  }},\n  \"scripts\": {{\n    \"dev\": \"ream dev\",\n    \"build\": \"ream build\",\n    \"start\": \"ream start\",\n    \"test\": \"{}\"\n  }},\n  \"dependencies\": {{\n    {}\n  }},\n  \"devDependencies\": {{\n    {}\n  }},\n  \"engines\": {{\n    \"node\": \">=24.0.0\"\n  }}\n}}", name, boundaries, imports, test_script, deps.join(",\n    "), dev_deps.join(",\n    "))
}

/// Does this template start the application from the rc file?
///
/// `api` and `web` do. `slim` builds its own Ignitor inline and `microservice`
/// has none at all, so neither has an rc file a suite could boot from.
fn boots_its_app(template: &str) -> bool {
    matches!(template, "api" | "web")
}

fn tsconfig() -> String {
    // Extend the framework-shipped base — apps only declare `paths` + their
    // own `include`. Strict / target / decorators / etc. all come from the
    // base so a Ream bump can adjust them across the ecosystem at once.
    let paths = "      \"#app/WILDCARD\": [\"./app/WILDCARD\"],\n      \"#modules/WILDCARD\": [\"./app/modules/WILDCARD\"],\n      \"#middleware/WILDCARD\": [\"./app/middleware/WILDCARD\"],\n      \"#exceptions/WILDCARD\": [\"./app/exceptions/WILDCARD\"],\n      \"#config/WILDCARD\": [\"./config/WILDCARD\"],\n      \"#providers/WILDCARD\": [\"./providers/WILDCARD\"],\n      \"#start/WILDCARD\": [\"./start/WILDCARD\"]".replace("WILDCARD", "*");
    format!("{{\n  \"extends\": \"@c9up/ream/tsconfig.app.json\",\n  \"compilerOptions\": {{\n    \"rootDir\": \"./\",\n    \"paths\": {{\n{}\n    }}\n  }},\n  \"include\": [\"app\", \"bin\", \"config\", \"providers\", \"start\", \"tests\", \"reamrc.ts\"]\n}}", paths)
}

/// `.swcrc` for swc-node + unplugin-swc — extends the framework-shipped
/// base via SWC's native `extends` field. Decorator metadata is mandatory
/// for IoC ctor-injection; without this file every `@inject()` controller
/// resolves `undefined` for its dependencies.
fn swcrc() -> String {
    "{\n  \"extends\": \"@c9up/ream/swcrc.app.json\"\n}\n".to_string()
}

/// Written only when a key cannot be generated. The framework's cookie signer
/// refuses it outright, so it never becomes a live signing key.
pub const PLACEHOLDER_APP_KEY: &str = "change-me-to-a-unique-32+-byte-secret!!";

fn env_file(name: &str, database: &str) -> String {
    let db_name = name.replace('-', "_");
    // APP_KEY signs cookies, sessions and CSRF tokens, so every app gets its OWN
    // random key at creation — the way `generate:key` mints one. A shared
    // placeholder would mean every scaffolded app signs with a value anybody
    // can read in this repository, which is not a secret at all.
    //
    // If node cannot be reached the placeholder is written instead: refusing to
    // create the project over it would be worse, and the cookie signer refuses
    // this exact value, so it cannot quietly reach production.
    let generated =
        crate::commands::generate_app_key().unwrap_or_else(|_| PLACEHOLDER_APP_KEY.to_string());
    let app_key = format!("APP_KEY={}\n", generated);
    let app_key = app_key.as_str();
    if database == "postgres" {
        format!("APP_NAME={}\n{}NODE_ENV=development\nPORT=3000\n\nDB_CONNECTION=postgres\nDB_HOST=localhost\nDB_PORT=5432\nDB_DATABASE={}\nDB_USER=postgres\nDB_PASSWORD=secret\n", name, app_key, db_name)
    } else {
        format!("APP_NAME={}\n{}NODE_ENV=development\nPORT=3000\n\nDB_CONNECTION=sqlite\nDB_FILENAME=./data/{}.sqlite\n", name, app_key, name)
    }
}

/// Variables `.env.example` names without their value: a committed file must
/// not hold a secret, even a development one.
const SECRET_ENV_KEYS: &[&str] = &["APP_KEY", "DB_PASSWORD"];

/// `.env` with the secrets emptied, line for line.
fn env_example(env: &str) -> String {
    env.lines()
        .map(|line| match line.split_once('=') {
            Some((key, _)) if SECRET_ENV_KEYS.contains(&key) => format!("{key}=\n"),
            _ => format!("{line}\n"),
        })
        .collect()
}

/// `start/env.ts` — the runtime validation of the environment, in the shape the
/// framework's `Env.create` expects.
///
/// This is what makes a missing `APP_KEY` a boot failure rather than a surprise
/// on the first response that tries to sign a cookie. Config files read their
/// values through it (`import env from '#start/env.js'`), which also loads the
/// `.env` files as an import side-effect, in every flow — server, console and
/// tests alike.
fn start_env(database: &str) -> String {
    let db_vars = if database == "postgres" {
        "  DB_CONNECTION: Env.schema.enum(['postgres', 'sqlite'] as const),\n  DB_HOST: Env.schema.string({ format: 'host' }),\n  DB_PORT: Env.schema.number(),\n  DB_DATABASE: Env.schema.string(),\n  DB_USER: Env.schema.string(),\n  DB_PASSWORD: Env.schema.string.optional(),"
    } else {
        "  DB_CONNECTION: Env.schema.enum(['postgres', 'sqlite'] as const),\n  DB_FILENAME: Env.schema.string(),"
    };
    format!(
        "import {{ Env }} from '@c9up/ream'\n\nexport default await Env.create(new URL('../', import.meta.url), {{\n  APP_NAME: Env.schema.string(),\n  // Signs cookies, sessions and CSRF tokens. Required: without it the app\n  // refuses to start, rather than serving unsigned values that read as signed.\n  // A secret, so it prints as [redacted]; `.release()` reads the value.\n  APP_KEY: Env.schema.secret(),\n  NODE_ENV: Env.schema.enum(['development', 'production', 'test'] as const),\n  PORT: Env.schema.number(),\n{}\n}})\n",
        db_vars
    )
}

/// The `tests` block `ream test` reads its suites out of.
///
/// Two suites, the split AdonisJS scaffolds: `unit` for what needs nothing
/// started, `functional` for what talks to a booted server. Only `functional`
/// pays for the server, because only its hook starts one.
const TESTS_BLOCK: &str = "  tests: {\n    suites: [\n      { name: 'unit', files: ['tests/unit/**/*.test.ts'], timeout: 2000 },\n      { name: 'functional', files: ['tests/functional/**/*.test.ts'], timeout: 30000 },\n    ],\n  },\n";

/// `tests/bootstrap.ts` — how the suites reach the application.
///
/// The server is started by the `functional` suite's hook rather than at plugin
/// time, so a unit test file boots nothing. `start()` hands back its own
/// teardown, which is why the hook is one line and there is no matching
/// `teardown` to forget.
///
/// The module EXPORTS `plugins`, `runnerHooks` and `configureSuite`; it never
/// calls `configure()` itself. helix imports it and calls `configure()` with
/// those exports and the name of the suite being run. A `configure()` written
/// in the file ran at import time with no suite at all, so the hook only ever
/// saw `default`, `functional` never started its server, and a fresh project
/// failed its own first test.
const TEST_BOOTSTRAP: &str = r##"import type { ConfigureOptions, Plugin, RunnerHook } from '@c9up/helix'
import { apiClient } from '@c9up/helix-plugin-ream'
import { Ignitor } from '@c9up/ream'
import { createHyperServerFactory } from '@c9up/ream/bootstrap'
import { createTestUtils } from '@c9up/ream/testing/utils'

const APP_ROOT = new URL('../', import.meta.url)

export const testUtils = createTestUtils(async (port) => {
  const ignitor = await new Ignitor(APP_ROOT, {
    port,
    serverFactory: createHyperServerFactory(),
  })
    .useRcFile((await import('../reamrc.js')).default)
    // `testMode()`, not `httpServer()`: the suite still gets a server (the
    // factory above is what asks for one), but the application declares itself
    // as `test`. That is what a provider entry's `environment: ['web']` reads,
    // so a scheduler or a worker can be kept out of a test run declaratively
    // instead of firing in the middle of it.
    .testMode()
    .start()

  // Port 0 asks the OS for a free one, so the caller has to be told which.
  return { port: await ignitor.port(), close: () => ignitor.stop() }
})

/**
 * The plugins every suite gets. helix reads this export, along with
 * `runnerHooks` and `configureSuite` below: this file never calls
 * `configure()` itself.
 */
export const plugins: Plugin[] = [apiClient({ testUtils })]

/**
 * Run once for the whole run, before and after every suite.
 */
export const runnerHooks: { setup: RunnerHook[]; teardown: RunnerHook[] } = {
  setup: [],
  teardown: [],
}

/**
 * Tap into each suite as it starts. Only `functional` pays for a server.
 */
export const configureSuite: ConfigureOptions['configureSuite'] = (suite) => {
  if (suite.name === 'functional') {
    return suite.setup(() => testUtils.httpServer().start())
  }
}
"##;

/// A first test, so `ream test` answers on a fresh project.
const FIRST_TEST: &str = r##"import { test } from '@c9up/helix'

test('the root route answers', async ({ client }) => {
  await client.get('/').assertOk()
})
"##;

fn reamrc(template: &str) -> String {
    // slim AND microservice get an empty reamrc: the microservice template only
    // writes a standalone bin/server.ts (EventBus, no Ignitor/reamrc) and never
    // creates #start/routes, #start/kernel, or providers/AppProvider — so the
    // non-slim preloads would fail to resolve for any reamrc-driven command
    // (audit 2026-06-13).
    if template == "microservice" {
        return "import { defineConfig } from '@c9up/ream'\n\nexport default defineConfig({\n  providers: [],\n  preloads: [],\n})\n".to_string();
    }
    if template == "slim" {
        return "import { defineConfig } from '@c9up/ream'\n\nexport default defineConfig({\n  providers: [],\n  preloads: [],\n})\n".to_string();
    }
    // The web template pre-wires the session/cookie auth kit: sigil (hashing),
    // warden (auth strategies), and blackhole (signed-CSRF + security headers)
    // providers, on top of the api set.
    if template == "web" {
        return format!(
            "import {{ defineConfig }} from '@c9up/ream'\n\nexport default defineConfig({{\n  providers: [\n    () => import('@c9up/sigil/provider'),\n    () => import('@c9up/warden/provider'),\n    () => import('@c9up/blackhole/provider'),\n    () => import('@c9up/ream/events/provider'),\n    () => import('#providers/AppProvider.js'),\n  ],\n  preloads: [\n    () => import('#start/routes.js'),\n    () => import('#start/kernel.js'),\n  ],\n{}}})\n",
            TESTS_BLOCK
        );
    }
    // api: blackhole, for the protective headers its kernel mounts.
    format!(
        "import {{ defineConfig }} from '@c9up/ream'\n\nexport default defineConfig({{\n  providers: [\n    () => import('@c9up/blackhole/provider'),\n    () => import('@c9up/ream/events/provider'),\n    () => import('#providers/AppProvider.js'),\n  ],\n  preloads: [\n    () => import('#start/routes.js'),\n    () => import('#start/kernel.js'),\n  ],\n{}}})\n",
        TESTS_BLOCK
    )
}

/// Shared skeleton for the api + web templates: server entry, AppProvider, and
/// a root route. Each template adds its own `start/kernel.ts` on top (write_file
/// refuses to overwrite, so the kernel must NOT be written here).
fn write_app_base(root: &Path, name: &str) -> Result<(), String> {
    write_file(root, "tests/bootstrap.ts", TEST_BOOTSTRAP)?;
    write_file(root, "tests/functional/root.test.ts", FIRST_TEST)?;
    write_file(
        root,
        "bin/server.ts",
        "import { Ignitor, prettyPrintError } from '@c9up/ream'\nimport { createHyperServerFactory } from '@c9up/ream/bootstrap'\n\nconst APP_ROOT = new URL('../', import.meta.url)\n\n// PORT is deliberately NOT read here. `#start/env` is what loads `.env`, and\n// it runs in `booting()` below, so a port read now would only ever see the\n// shell's environment. The Ignitor reads it when it binds.\nnew Ignitor(APP_ROOT, {\n  serverFactory: createHyperServerFactory(),\n})\n  .tap((app) => {\n    // Validates the environment against start/env.ts before anything boots,\n    // so a missing APP_KEY stops the app here rather than on the first\n    // response that tries to sign a cookie.\n    app.booting(async () => {\n      await import('#start/env.js')\n    })\n  })\n  .useRcFile((await import('../reamrc.js')).default)\n  .httpServer()\n  .start()\n  .then(async (app) => {\n    // Ask the server what it BOUND rather than recomputing it: in development an\n    // occupied port is stepped past, and a banner that guesses sends you to an\n    // address nothing is listening on.\n    console.log(`\\n  ➜ Ream ready on http://${app.host()}:${await app.port()}\\n`)\n  })\n  .catch((err) => {\n    prettyPrintError(err)\n    process.exit(1)\n  })\n",
    )?;
    write_file(root, "providers/AppProvider.ts", "import { Provider } from '@c9up/ream'\n\nexport default class AppProvider extends Provider {\n  register() {}\n  async boot() {}\n  async start() {}\n  async ready() {}\n  async shutdown() {}\n}\n")?;
    write_file(root, "start/routes.ts", &format!("import router from '@c9up/ream/services/router'\n\nrouter.get('/', async ({{ response }}) => {{\n  response.status(200).json({{ name: '{}', status: 'running' }})\n}})\n", name))?;
    Ok(())
}

fn write_api_template(root: &Path, name: &str) -> Result<(), String> {
    write_app_base(root, name)?;
    // The body parser is what parses a request body: without it every JSON
    // POST reads as `{}`. Router middleware, so it only runs for a matched
    // route; its settings come from `config/bodyparser.ts` when the app adds one.
    //
    // Blackhole in two halves, as `ream configure @c9up/blackhole` mounts it:
    // the server half answers every request, a 404 included (headers, shield,
    // CORS, rate limit); the router half runs after the body parser.
    write_file(
        root,
        "start/kernel.ts",
        r#"import router from '@c9up/ream/services/router'
import server from '@c9up/ream/services/server'

/**
 * The server middleware stack runs on every request, even one no route
 * matches: the protective headers, CORS and the rate limit reach a 404 too.
 */
server.use([
  async (ctx, next) => {
    const start = Date.now()
    await next()
    ctx.response.header('x-response-time', `${Date.now() - start}ms`)
  },
  () => import('@c9up/blackhole/server_middleware'),
])

/**
 * The router middleware stack runs on every request with a matched route.
 */
router.use([
  () => import('@c9up/ream/bodyparser_middleware'),
  () => import('@c9up/blackhole/middleware'),
])
"#,
    )?;

    // The headers that matter for a JSON API, and a CORS policy that allows
    // no origin until one is listed: the upstream API kit's shield and cors
    // settings (CSRF and CSP off, X-Frame DENY, HSTS, nosniff, credentials).
    //
    // NAMED DEVIATION (safer) — upstream reflects every origin in development
    // (`origin: app.inDev ? true : []`). With `credentials: true` that hands
    // any site the developer's cookies, and blackhole refuses the pair at
    // boot, so the list starts empty in every environment.
    write_file(
        root,
        "config/blackhole.ts",
        r#"import { defineConfig } from '@c9up/blackhole/config'

export default defineConfig({
  // An API authenticates with tokens, which a browser does not attach to a
  // cross-site request on its own: no CSRF token to check. Turn it on (with
  // `secret`) if this API ever authenticates with a cookie.
  csrf: false,

  // A content security policy guards HTML pages; an API serves none.
  csp: { enabled: false },

  // Each on with a hardened default; turn one off with `{ enabled: false }`.
  xFrame: { enabled: true, action: 'DENY' },
  hsts: { enabled: true, maxAge: '180 days' },
  contentTypeSniffing: { enabled: true },

  // Which web pages may call this API from a browser. None until you list
  // them, e.g. `origin: ['https://app.example.com']`.
  cors: {
    origin: [],
    credentials: true,
  },
})
"#,
    )?;
    Ok(())
}

/// Web template — the api skeleton plus the session/cookie auth kit: a
/// security-aware kernel (blackhole's two halves, cookie session, silent
/// auth), the refusing `auth` middleware, and auth + blackhole config, in the
/// shape of the upstream web kit's kernel.
fn write_web_template(root: &Path, name: &str) -> Result<(), String> {
    write_app_base(root, name)?;

    // Server tier: blackhole's server half answers every request, one no route
    // matches included, so a 404 carries the protective headers and the rate
    // limit counts it, as `ream configure @c9up/blackhole` mounts it.
    //
    // Router tier: body parser → cookie session → blackhole (signed CSRF) →
    // silent auth. CSRF runs AFTER the body parser because the token of a form
    // post arrives IN the body, and the session runs BEFORE silent auth so the
    // session guard finds the signed-in user.
    //
    // Silent auth only reads who is signed in, through warden's authenticator,
    // which records the guard that vouched (`authenticatedViaGuard`): that is
    // what a route's `.guard('session')` checks. Refusing is the job of the
    // named `auth` middleware, the name it has everywhere else.
    //
    // Each entry is a lazy import of a middleware CLASS, which is all
    // `router.use()` takes: the container builds it, and its settings come from
    // its `config/*.ts` file.
    write_file(
        root,
        "start/kernel.ts",
        r#"import router from '@c9up/ream/services/router'
import server from '@c9up/ream/services/server'

/**
 * The server middleware stack runs on every request, even one no route
 * matches: the protective headers and the rate limit reach a 404 too.
 */
server.use([
  () => import('@c9up/blackhole/server_middleware'),
])

/**
 * The router middleware stack runs on every request with a matched route.
 * Silent auth reads who is signed in and never refuses anybody.
 */
router.use([
  () => import('@c9up/ream/bodyparser_middleware'),
  () => import('@c9up/ream/session_middleware'),
  () => import('@c9up/blackhole/middleware'),
  () => import('@c9up/warden/silent-auth'),
])

/**
 * Named middleware, attached to the routes or groups that need it:
 *
 *   router.get('/dashboard', handler).use(middleware.auth())
 *
 * refuses a request nobody is signed in to. `.guard('session')` on a route
 * does the same through the route gate.
 */
export const middleware = router.named({
  auth: () => import('#middleware/auth_middleware.js'),
})
"#,
    )?;

    // Cookie session — the data lives in the cookie itself, signed with APP_KEY.
    write_file(
        root,
        "config/session.ts",
        r#"import env from '#start/env.js'
import { defineConfig } from '@c9up/ream/session/config'

export default defineConfig({
  store: 'cookie',
  // Through the validated environment, never `process.env` directly: the
  // schema in start/env.ts is what guarantees the key is there at all, and
  // reading around it gives back `string | undefined` typed as a string.
  // Released here, where the raw key is needed, and nowhere else.
  secret: env.get('APP_KEY').release(),
})
"#,
    )?;

    // Session-first auth (AdonisJS web-kit shape). Add a `jwt` block and select
    // it per-route with `@Guard('jwt')` if you also expose an API.
    write_file(
        root,
        "config/auth.ts",
        r#"import type { UserPayload } from '@c9up/warden'

export default {
  defaultStrategy: 'session',
  session: {
    // TODO: resolve your authenticated user from the session-stored id.
    async findUser(_id: string | number): Promise<UserPayload | null> {
      return null
    },
  },
}
"#,
    )?;

    // Signed double-submit CSRF (HMAC over APP_KEY). Cookie/session routes are
    // protected; add Bearer-only API prefixes to `exceptRoutes` (Bearer is
    // CSRF-immune, so it needs no token).
    write_file(
        root,
        "config/blackhole.ts",
        r#"import env from '#start/env.js'
import { defineConfig } from '@c9up/blackhole/config'

export default defineConfig({
  xss: true,
  csrf: { exceptRoutes: [] },
  // Through the validated environment, never `process.env` directly: the
  // schema in start/env.ts is what guarantees the key is there at all, and
  // reading around it gives back `string | undefined` typed as a string.
  // Released here, where the raw key is needed, and nowhere else.
  secret: env.get('APP_KEY').release(),
})
"#,
    )?;

    // The refusing middleware, under the name it has in the upstream kit and
    // in the auth guide. It authenticates with warden's authenticator, which
    // silent auth has already put on `ctx.auth`.
    write_file(root, "app/middleware/auth_middleware.ts", AUTH_MIDDLEWARE)?;

    Ok(())
}

fn write_slim_template(root: &Path, _name: &str) -> Result<(), String> {
    write_file(
        root,
        "bin/server.ts",
        "import { Ignitor } from '@c9up/ream'\nimport { createHyperServerFactory } from '@c9up/ream/bootstrap'\n\n// The Ignitor reads PORT when it binds, which is after `booting()` has loaded\n// `.env`; reading it here would see only the shell's environment.\nconst app = new Ignitor({\n  serverFactory: createHyperServerFactory(),\n})\n  .tap((app) => {\n    // Validates the environment against start/env.ts before anything boots,\n    // so a missing APP_KEY stops the app here rather than on the first\n    // response that tries to sign a cookie.\n    app.booting(async () => {\n      await import('#start/env.js')\n    })\n  })\n  .httpServer()\n  .routes((router) => {\n    // Parses request bodies: without it every JSON POST reads as `{}`.\n    router.use([\n      () => import('@c9up/ream/bodyparser_middleware'),\n    ])\n    router.get('/', async ({ response }) => {\n      response.status(200).send('Hello from Ream!')\n    })\n  })\n\nawait app.start()\nconsole.log(`\\n  ➜ Ream ready on http://${app.host()}:${await app.port()}\\n`)\n",
    )?;
    Ok(())
}

fn write_microservice_template(root: &Path, name: &str) -> Result<(), String> {
    write_file(root, "bin/server.ts", &format!("import {{ EventBus }} from '@c9up/ream/events'\nimport {{ Logger, ConsoleChannel }} from '@c9up/spectrum'\n\nconst bus = new EventBus()\nconst logger = new Logger({{\n  level: 'info',\n  channels: [new ConsoleChannel('pretty')],\n}})\n\nbus.subscribe('order.*', (eventJson) => {{\n  const event = JSON.parse(eventJson)\n  logger.info(`Received: ${{event.name}}`)\n}})\n\nlogger.info('{} microservice started')\n", name))?;
    Ok(())
}

/// `app/middleware/auth_middleware.ts` of the web template.
///
/// The upstream kit's `auth` middleware: `authenticateUsing(guards)` throws
/// `E_UNAUTHORIZED_ACCESS` when no guard vouches for the request. Without
/// warden's authenticator on `ctx.auth` (no `@c9up/warden/provider`), nobody
/// can be signed in, and the request is refused with the same body.
const AUTH_MIDDLEWARE: &str = r#"import type { HttpContext } from '@c9up/ream'

/**
 * Refuses a request nobody is signed in to. Registered as the named `auth`
 * middleware in start/kernel.ts:
 *
 *   router.get('/dashboard', handler).use(middleware.auth())
 *   router.get('/admin', handler).use(middleware.auth({ guards: ['session'] }))
 *
 * `@c9up/warden/silent-auth`, which runs on every route, only reads who is
 * signed in: this middleware is the one that refuses.
 */
export default class AuthMiddleware {
  /**
   * Where a browser is sent when nobody is signed in, e.g. '/login'. Left
   * unset, the request is answered 401.
   */
  redirectTo: string | undefined = undefined

  async handle(
    ctx: HttpContext,
    next: () => Promise<void>,
    options: { guards?: string[] } = {}
  ) {
    if (typeof ctx.auth.authenticateUsing !== 'function') {
      ctx.response
        .status(401)
        .json({ error: { code: 'E_UNAUTHORIZED_ACCESS', message: 'Unauthorized access' } })
      return
    }
    await ctx.auth.authenticateUsing(options.guards, { loginRoute: this.redirectTo })
    await next()
  }
}
"#;

/// What a new project keeps out of git.
///
/// The secrets: every environment file the loader reads that is not
/// `.env.example` (`.env.<NODE_ENV>.local`, `.env.local`, `.env`; the
/// `.env.<NODE_ENV>` files are the shared, committed defaults), the update
/// signing key `ream generate:update-key` writes, and an Android release
/// keystore, which `ream android:build --release` tells the developer to
/// create.
const GITIGNORE: &str = "node_modules/\ndist/\n*.sqlite\ndata/\n\n# Secrets\n.env\n.env.local\n.env.*.local\nrobledo.key\n*.keystore\n";

/// The dependencies whose install scripts a scaffolded app approves.
///
/// pnpm refuses to install (ERR_PNPM_IGNORED_BUILDS) while a dependency's
/// build script is neither approved nor denied, and it writes a placeholder
/// into this file for someone to fill in. `@swc/core` is the one every
/// template reaches, through `@swc-node/register`: it downloads the native
/// compiler `ream dev` and `ream test` load the app with.
///
/// From pnpm 11 these settings are read ONLY from `pnpm-workspace.yaml`, never
/// from `package.json`. `allowBuilds` is the pnpm 11+ key, and
/// `onlyBuiltDependencies` the same approval for pnpm 10.
const PNPM_WORKSPACE: &str =
    "allowBuilds:\n  '@swc/core': true\nonlyBuiltDependencies:\n  - '@swc/core'\n";

/// Reject an unknown flag value, naming what was allowed — rather than
/// scaffolding something the user did not ask for.
pub fn validate(flag: &str, allowed: &[&str], given: Option<&str>) -> Result<(), String> {
    match given {
        Some(value) if !allowed.contains(&value) => Err(format!(
            "Unknown --{} '{}' — expected one of: {}",
            flag,
            value,
            allowed.join(", ")
        )),
        _ => Ok(()),
    }
}

/// Resolve one choice: the flag if given, the default under `--yes`, else a
/// prompt.
fn choose(flag: &str, allowed: &[&str], given: Option<&str>, yes: bool) -> Result<String, String> {
    if let Some(value) = given {
        return Ok(value.to_string());
    }
    if yes {
        return Ok(allowed[0].to_string());
    }
    let index = Select::new()
        .with_prompt(format!("Select a {}", flag))
        .items(allowed)
        .default(0)
        .interact()
        // dialoguer fails here when there is no terminal to read from, and its
        // own message says nothing about how to proceed.
        .map_err(|e| {
            format!(
                "Cannot prompt for --{} ({}). Pass --{} <{}> or --yes to take the default.",
                flag,
                e,
                flag,
                allowed.join("|")
            )
        })?;
    Ok(allowed[index].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn unique_root(label: &str) -> std::path::PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "ream-cli-scaffold-{}-{}-{}",
            label,
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::canonicalize(&root).unwrap()
    }

    /// Sub-dir invocation: write_file uses the canonical root passed by the
    /// caller (mirrors `run()`'s top-of-function canonicalization), so the
    /// write succeeds and lands at the expected path regardless of the
    /// process's current working directory.
    #[test]
    fn microservice_reamrc_has_no_phantom_preloads() {
        // The microservice template only writes bin/server.ts, so its reamrc must
        // not preload #start/routes, #start/kernel, or providers/AppProvider —
        // those files never exist (audit 2026-06-13).
        let rc = reamrc("microservice");
        assert!(rc.contains("preloads: []"));
        assert!(!rc.contains("#start/routes"));
        assert!(!rc.contains("AppProvider"));
    }

    #[test]
    fn write_file_anchors_to_the_canonical_root_passed_by_the_caller() {
        let root = unique_root("anchor");
        write_file(&root, "config/app.ts", "export const x = 1\n").unwrap();
        let written = root.join("config/app.ts");
        assert!(written.exists(), "expected file to be written under root");
        let bytes = fs::read_to_string(&written).unwrap();
        assert_eq!(bytes, "export const x = 1\n");
        let _ = fs::remove_dir_all(&root);
    }

    /// Symlink rejection: a pre-existing leaf symlink at the target path is
    /// refused regardless of where the symlink points (defense-in-depth: the
    /// canonicalize-parent check would still pass if the symlink stays inside
    /// the project tree).
    #[cfg(unix)]
    #[test]
    fn write_file_refuses_to_write_through_a_leaf_symlink() {
        use std::os::unix::fs::symlink;
        let root = unique_root("symlink-leaf");
        let real_target = root.join("real.ts");
        fs::write(&real_target, "// real").unwrap();
        symlink(&real_target, root.join("alias.ts")).unwrap();
        let err = write_file(&root, "alias.ts", "// new").expect_err(
            "writing through an existing leaf symlink must error, not silently overwrite",
        );
        assert!(
            err.contains("leaf symlink"),
            "unexpected error message: {}",
            err
        );
        // The original target still has its pre-symlink content.
        let preserved = fs::read_to_string(&real_target).unwrap();
        assert_eq!(preserved, "// real");
        let _ = fs::remove_dir_all(&root);
    }

    /// Component-level escape: an absolute path on the right-hand side of
    /// `Path::join` discards `root` entirely. The component walk must
    /// reject `RootDir` (and `Prefix` on Windows) so the function refuses
    /// before it computes a path that would escape.
    #[test]
    fn write_file_rejects_absolute_path() {
        let root = unique_root("absolute-reject");
        let err = write_file(&root, "/etc/passwd-spoof", "// nope")
            .expect_err("absolute path must be rejected at the component check");
        assert!(
            err.contains("outside project root"),
            "unexpected error message: {}",
            err
        );
        // No file was created anywhere we can observe.
        let _ = fs::remove_dir_all(&root);
    }

    /// The empty directory `ream new` decided to fill is checked again once
    /// the prompts are answered: what was planted in it, or swapped for it,
    /// while they were open is refused.
    #[test]
    fn a_reused_directory_is_checked_again_after_the_prompts() {
        let target = unique_root("reuse-planted");
        assert!(existing_empty_dir(&target, "app").unwrap());
        // Planted in the prompt window: pnpm would run it on install.
        fs::write(target.join(".pnpmfile.cjs"), "module.exports = {}").unwrap();
        let err = claim_reused_dir(&target, "app").expect_err("a planted file must be refused");
        assert!(err.contains("not empty"), "unexpected error message: {err}");
        let _ = fs::remove_dir_all(&target);
    }

    #[cfg(unix)]
    #[test]
    fn a_reused_directory_swapped_for_a_link_is_refused() {
        use std::os::unix::fs::symlink;
        let base = unique_root("reuse-swapped");
        let elsewhere = unique_root("reuse-swapped-elsewhere");
        let target = base.join("app");
        fs::create_dir(&target).unwrap();
        assert!(existing_empty_dir(&target, "app").unwrap());
        fs::remove_dir(&target).unwrap();
        symlink(&elsewhere, &target).unwrap();
        let err = claim_reused_dir(&target, "app").expect_err("a swapped link must be refused");
        assert!(
            err.contains("symbolic link"),
            "unexpected error message: {err}"
        );
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&elsewhere);
    }

    /// A directory every user may write to is one anyone can drop an
    /// `.npmrc` or a `.pnpmfile.cjs` into before the install runs.
    #[cfg(unix)]
    #[test]
    fn a_reused_directory_writable_by_everyone_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let target = unique_root("reuse-world-writable");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o777)).unwrap();
        let err = claim_reused_dir(&target, "app").expect_err("a 0777 directory must be refused");
        assert!(
            err.contains("every user"),
            "unexpected error message: {err}"
        );
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        let claimed = claim_reused_dir(&target, "app").unwrap();
        assert_eq!(claimed, fs::canonicalize(&target).unwrap());
        let _ = fs::remove_dir_all(&target);
    }

    /// `..` is refused, not stripped or resolved: a path that climbs out of
    /// the root, or climbs back into it, never reaches the filesystem.
    #[test]
    fn write_file_refuses_a_parent_segment() {
        let base = unique_root("parent-segment");
        let root = base.join("app");
        fs::create_dir(&root).unwrap();
        for path in ["../escape.txt", "a/../../escape.txt", "a/../inside.txt"] {
            let err = write_file(&root, path, "// nope")
                .expect_err("a `..` segment must be refused before anything is created");
            assert!(err.contains("outside project root"), "{path}: {err}");
        }
        assert!(!base.join("escape.txt").exists());
        assert!(!root.join("inside.txt").exists());
        assert!(
            !root.join("a").exists(),
            "no directory is created on the way"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn write_file_refuses_a_nul_byte() {
        let root = unique_root("nul-byte");
        let err = write_file(&root, "config/app.ts\0.js", "// nope")
            .expect_err("a NUL byte must be refused");
        assert!(err.contains("NUL"), "unexpected error message: {err}");
        assert!(!root.join("config").exists());
        let _ = fs::remove_dir_all(&root);
    }

    /// A directory inside the root that is a symlink pointing out: the file is
    /// refused, and so is every directory `create_dir_all` would have made
    /// on the far side of the link before the realpath check ran.
    #[cfg(unix)]
    #[test]
    fn write_file_refuses_a_symlinked_subdirectory() {
        use std::os::unix::fs::symlink;
        let root = unique_root("symlink-dir");
        let outside = unique_root("symlink-dir-outside");
        symlink(&outside, root.join("app")).unwrap();

        let err = write_file(&root, "app/x.ts", "// nope")
            .expect_err("a symlinked subdirectory must be refused");
        assert!(err.contains("symlink"), "unexpected error message: {err}");

        let err = write_file(&root, "app/models/x.ts", "// nope")
            .expect_err("a deeper path through the same link must be refused");
        assert!(err.contains("symlink"), "unexpected error message: {err}");

        assert_eq!(
            fs::read_dir(&outside).unwrap().count(),
            0,
            "nothing may be written or created outside the root"
        );
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }

    /// O_EXCL: a pre-existing regular file (no symlink, no hardlink, just
    /// a plain file planted in a TOCTOU window) is refused atomically by
    /// the kernel — closes the race between the leaf-symlink check and
    /// the write.
    #[test]
    fn write_file_refuses_to_overwrite_existing_regular_file() {
        let root = unique_root("o-excl");
        let target = root.join("collision.ts");
        fs::write(&target, "// original").unwrap();
        let err = write_file(&root, "collision.ts", "// new")
            .expect_err("writing onto an existing regular file must error (O_EXCL guarantee)");
        // create_new returns ErrorKind::AlreadyExists → "File exists".
        assert!(
            err.contains("Failed to create") || err.contains("exists"),
            "unexpected error message: {}",
            err
        );
        // Original content untouched.
        let preserved = fs::read_to_string(&target).unwrap();
        assert_eq!(preserved, "// original");
        let _ = fs::remove_dir_all(&root);
    }

    /// `tsconfig.json` extends the framework-shipped base so future Ream
    /// strictness bumps reach every scaffolded app at once. Asserts the
    /// extends pointer is present and the app-side surface stays minimal
    /// (paths + include only).
    /// A scaffolded app tests with the runner `ream test` drives, and does not
    /// ship the loader the CLI refuses.
    ///
    /// `tsx` was a devDependency of every generated project while `ream dev`
    /// went out of its way not to use it — esbuild cannot emit
    /// `design:paramtypes`, so an entry run through it gets a container where
    /// every injected dependency is `undefined`. And `scripts.test` said
    /// `vitest run` while the framework's own command is `ream test`.
    /// A new project starts at 0.1.0, and its `ream` scripts resolve the CLI
    /// from its own dependencies — not a global binary a CI runner lacks, nor
    /// the unrelated npm package `npx ream` fetches.
    #[test]
    fn a_new_project_starts_at_0_1_0_and_carries_its_cli() {
        for template in ["api", "web", "slim", "microservice"] {
            let manifest = package_json("demo", template);
            assert!(
                manifest.contains("\"version\": \"0.1.0\""),
                "{template}: {manifest}"
            );
            let parsed: serde_json::Value = serde_json::from_str(&manifest)
                .unwrap_or_else(|e| panic!("{template}: invalid JSON ({e}):\n{manifest}"));
            assert_eq!(
                parsed["devDependencies"]["@c9up/ream-cli"],
                format!(
                    "^{}.{}.0",
                    env!("CARGO_PKG_VERSION_MAJOR"),
                    env!("CARGO_PKG_VERSION_MINOR")
                ),
                "{template}: {manifest}"
            );
        }
    }

    #[test]
    fn a_scaffolded_app_tests_with_the_runner_the_framework_drives() {
        let manifest = package_json("demo", "api");
        assert!(manifest.contains("\"test\": \"ream test\""), "{manifest}");
        assert!(manifest.contains("@c9up/helix"), "{manifest}");
        assert!(manifest.contains("@c9up/helix-plugin-ream"), "{manifest}");
        assert!(
            !manifest.contains("tsx"),
            "tsx is still declared: {manifest}"
        );
        assert!(!manifest.contains("vitest"), "{manifest}");

        // No rc file to read suites from, so `ream test` has nothing to read.
        let slim = package_json("demo", "slim");
        assert!(slim.contains("\"test\": \"helix test\""), "{slim}");
        assert!(!slim.contains("@c9up/helix-plugin-ream"), "{slim}");
    }

    /// The suites are declared where `ream test` looks for them, and the
    /// bootstrap that boots the app for them is written.
    #[test]
    fn the_app_templates_declare_their_suites_and_a_bootstrap() {
        for template in ["api", "web"] {
            let rc = reamrc(template);
            assert!(rc.contains("tests: {"), "{template}: {rc}");
            assert!(rc.contains("name: 'unit'"), "{template}: {rc}");
            assert!(rc.contains("name: 'functional'"), "{template}: {rc}");
        }

        let root = unique_root("suites");
        write_api_template(&root, "demo").unwrap();
        let bootstrap = fs::read_to_string(root.join("tests/bootstrap.ts")).unwrap();
        // helix imports this module and calls `configure()` itself, with the
        // suite's name. A `configure()` in the file runs at import time against
        // a suite named `default`, so `functional` never starts its server.
        for export in [
            "export const plugins",
            "export const runnerHooks",
            "export const configureSuite",
        ] {
            assert!(
                bootstrap.contains(export),
                "missing `{export}` — got:\n{bootstrap}"
            );
        }
        assert!(
            !bootstrap.contains("configure({") && !bootstrap.contains("import { configure"),
            "the bootstrap must export its hooks, not call configure() — got:\n{bootstrap}"
        );
        // Only `functional` pays for a server: a unit test file boots nothing.
        assert!(
            bootstrap.contains("suite.name === 'functional'"),
            "{bootstrap}"
        );
        assert!(
            bootstrap.contains("testUtils.httpServer().start()"),
            "{bootstrap}"
        );
        // The suite declares itself as `test`, not as `web` — that is what a
        // provider entry's `environment: ['web']` reads, and it is the only
        // declarative way to keep a scheduler out of a test run.
        assert!(
            bootstrap.contains(".testMode()") && !bootstrap.contains("\n    .httpServer()"),
            "the test bootstrap must boot in test mode — got:\n{bootstrap}"
        );
        assert!(
            root.join("tests/functional/root.test.ts").exists(),
            "a fresh project must have something for `ream test` to run"
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// Every alias the docs use resolves in a fresh app, for Node.js and for
    /// TypeScript alike: `#exceptions/handler.js` was documented and missing.
    #[test]
    fn a_scaffolded_app_declares_every_documented_alias() {
        let manifest = package_json("demo", "api");
        let config = tsconfig();
        for (alias, target) in [
            ("#app/*", "./app/*"),
            ("#modules/*", "./app/modules/*"),
            ("#middleware/*", "./app/middleware/*"),
            ("#exceptions/*", "./app/exceptions/*"),
            ("#config/*", "./config/*"),
            ("#providers/*", "./providers/*"),
            ("#start/*", "./start/*"),
        ] {
            assert!(
                manifest.contains(&format!("\"{alias}\": \"{target}\"")),
                "package.json lacks {alias}: {manifest}"
            );
            assert!(
                config.contains(&format!("\"{alias}\": [\"{target}\"]")),
                "tsconfig.json lacks {alias}: {config}"
            );
        }
    }

    /// The modular layout the docs describe reloads its controllers in place,
    /// as `ream doctor` already suggests for it.
    #[test]
    fn hot_reload_covers_the_module_layout() {
        let manifest = package_json("demo", "api");
        assert!(
            manifest.contains("\"./app/modules/*/controllers/*.ts\""),
            "{manifest}"
        );
        assert!(
            manifest.contains("\"./app/modules/*/middleware/*.ts\""),
            "{manifest}"
        );
    }

    #[test]
    fn tsconfig_extends_the_framework_base() {
        let content = tsconfig();
        assert!(
            content.contains("\"extends\": \"@c9up/ream/tsconfig.app.json\""),
            "scaffolded tsconfig.json must extend @c9up/ream/tsconfig.app.json — got:\n{}",
            content
        );
        // The base owns strict/target/decorators — the app config must NOT
        // re-declare them (otherwise future Ream bumps stop propagating).
        assert!(!content.contains("\"strict\""), "app tsconfig leaks strict");
        assert!(
            !content.contains("\"emitDecoratorMetadata\""),
            "app tsconfig leaks emitDecoratorMetadata"
        );
    }

    /// `.swcrc` extends `@c9up/ream/swcrc.app.json` — decorator metadata is
    /// mandatory for `@inject()` IoC ctor resolution. Without this file,
    /// every scaffolded app boots with broken DI.
    #[test]
    fn swcrc_extends_the_framework_base() {
        let content = swcrc();
        assert!(
            content.contains("\"extends\": \"@c9up/ream/swcrc.app.json\""),
            "scaffolded .swcrc must extend @c9up/ream/swcrc.app.json — got:\n{}",
            content
        );
    }

    /// The environment is VALIDATED at boot, the way the framework's own
    /// `Env.create` is meant to be reached: `start/env.ts` declares the schema,
    /// and both entries import it from a `booting` hook.
    ///
    /// Without this, a missing `APP_KEY` is not a boot failure — it is a
    /// surprise on the first response that tries to sign a cookie.
    #[test]
    fn app_validates_its_environment_at_boot() {
        let root = unique_root("env-boot");
        write_api_template(&root, "demo").unwrap();
        let bin = fs::read_to_string(root.join("bin/server.ts")).unwrap();
        assert!(
            bin.contains("app.booting(") && bin.contains("#start/env.js"),
            "bin/server.ts must import #start/env from a booting hook — got:\n{}",
            bin
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// `@c9up/ream` loads `reflect-metadata` at the top of its entry, so a
    /// scaffolded project neither imports it nor declares it: the entries
    /// import `@c9up/ream` first, which is what defines the decorated classes
    /// after the polyfill.
    #[test]
    fn scaffold_leaves_reflect_metadata_to_ream() {
        assert!(!CONSOLE_ENTRY.contains("reflect-metadata"));
        assert!(CONSOLE_ENTRY.starts_with("import { Ignitor, prettyPrintError } from '@c9up/ream'"));
        for template in ["api", "web", "slim", "microservice"] {
            assert!(
                !package_json("demo", template).contains("reflect-metadata"),
                "{template}: package.json must not declare reflect-metadata"
            );
        }
        for (template, name) in [("api", "rm-api"), ("web", "rm-web"), ("slim", "rm-slim")] {
            let root = unique_root(name);
            match template {
                "api" => write_api_template(&root, "demo").unwrap(),
                "web" => write_web_template(&root, "demo").unwrap(),
                _ => write_slim_template(&root, "demo").unwrap(),
            }
            let bin = fs::read_to_string(root.join("bin/server.ts")).unwrap();
            assert!(
                bin.lines()
                    .next()
                    .is_some_and(|first| first.ends_with("from '@c9up/ream'")),
                "{template}: bin/server.ts must import @c9up/ream first — got:\n{bin}"
            );
            assert!(!bin.contains("reflect-metadata"), "{template}: {bin}");
            let _ = fs::remove_dir_all(&root);
        }
    }

    /// The port comes from the environment, and the environment is not loaded
    /// until `booting()` runs. A scaffold that reads PORT at construction bound
    /// 3000 while announcing whatever `.env` said — the banner lied because the
    /// two readers ran either side of the `.env` load.
    #[test]
    fn server_entry_never_reads_the_port_before_boot() {
        for (template, name) in [
            ("api", "port-api"),
            ("web", "port-web"),
            ("slim", "port-slim"),
        ] {
            let root = unique_root(name);
            match template {
                "api" => write_api_template(&root, "demo").unwrap(),
                "web" => write_web_template(&root, "demo").unwrap(),
                _ => write_slim_template(&root, "demo").unwrap(),
            }
            let bin = fs::read_to_string(root.join("bin/server.ts")).unwrap();
            assert!(
                !bin.contains("process.env.PORT"),
                "{template}: bin/server.ts must leave PORT to the Ignitor — got:\n{bin}"
            );
            assert!(
                bin.contains("await app.port()"),
                "{template}: the banner must report the port that was BOUND — got:\n{bin}"
            );
            let _ = fs::remove_dir_all(&root);
        }
    }

    /// The body parser is the only thing that parses a request body: without
    /// it, `request.body()` and `input()` read `{}` for every JSON POST. So
    /// every template that serves HTTP registers it as router middleware —
    /// api and web in their kernel, slim next to its inline routes.
    #[test]
    fn every_http_template_registers_the_body_parser() {
        let entry = "() => import('@c9up/ream/bodyparser_middleware')";
        for (template, file) in [
            ("api", "start/kernel.ts"),
            ("web", "start/kernel.ts"),
            ("slim", "bin/server.ts"),
        ] {
            let root = unique_root(&format!("bodyparser-{template}"));
            match template {
                "api" => write_api_template(&root, "demo").unwrap(),
                "web" => write_web_template(&root, "demo").unwrap(),
                _ => write_slim_template(&root, "demo").unwrap(),
            }
            let source = fs::read_to_string(root.join(file)).unwrap();
            let registered = source
                .find("router.use([")
                .and_then(|start| {
                    source[start..]
                        .find("])")
                        .map(|end| &source[start..start + end])
                })
                .is_some_and(|block| block.contains(entry));
            assert!(
                registered,
                "{template}: {file} must register {entry} in router.use([...]) — got:\n{source}"
            );
            let _ = fs::remove_dir_all(&root);
        }
    }

    /// `start/env.ts` requires APP_KEY, and there is no second hand-maintained
    /// type declaration to drift from it — the types come from `Env.create`.
    /// Declared as a secret, so the key prints as `[redacted]` in any log or
    /// JSON dump of the environment or of a config that holds it.
    #[test]
    fn start_env_requires_the_app_key() {
        let env = start_env("sqlite");
        assert!(
            env.contains("Env.create") && env.contains("APP_KEY: Env.schema.secret()"),
            "start/env.ts must require APP_KEY — got:\n{}",
            env
        );
        assert!(
            !env.contains("optional"),
            "APP_KEY must not be optional — got:\n{}",
            env
        );
    }

    #[test]
    fn the_launcher_is_read_from_the_user_agent_and_pnpm_is_the_fallback() {
        assert_eq!(
            launching_package_manager(Some("npm/10.8.0 node/v22.0.0 linux x64")),
            "npm"
        );
        assert_eq!(
            launching_package_manager(Some("yarn/4.5.0 npm/? node/v22")),
            "yarn"
        );
        assert_eq!(
            launching_package_manager(Some("pnpm/9.12.0 npm/? node/v22")),
            "pnpm"
        );
        // A launcher this command does not drive, or none at all.
        assert_eq!(
            launching_package_manager(Some("bun/1.1.0 npm/? node/v22")),
            "pnpm"
        );
        assert_eq!(launching_package_manager(Some("")), "pnpm");
        assert_eq!(launching_package_manager(None), "pnpm");
    }

    #[test]
    fn the_package_is_named_after_the_last_directory() {
        assert_eq!(project_name(Path::new("/w/apps/api")).unwrap(), "api");
        assert_eq!(project_name(Path::new("/w/apps/api/")).unwrap(), "api");
        assert!(project_name(Path::new("/w/My App")).is_err());
        assert!(project_name(Path::new("/w/..")).is_err());
    }

    /// `.env.example` is the committed record of what the app needs: every key
    /// of `.env`, with the secrets left empty.
    #[test]
    fn the_env_example_lists_every_key_without_the_secrets() {
        for database in ["postgres", "sqlite"] {
            let env = env_file("demo", database);
            let example = env_example(&env);
            let keys = |text: &str| -> Vec<String> {
                text.lines()
                    .filter_map(|line| line.split_once('='))
                    .map(|(key, _)| key.to_string())
                    .collect()
            };
            assert_eq!(keys(&env), keys(&example), "{database}");
            assert!(example.contains("APP_KEY=\n"), "{example}");
            let key = crate::envfile::read_env_value(&env, "APP_KEY").unwrap();
            assert!(!example.contains(&key), "the key leaked into:\n{example}");
            if database == "postgres" {
                assert!(example.contains("DB_PASSWORD=\n"), "{example}");
                assert!(example.contains("DB_HOST=localhost\n"), "{example}");
            }
            assert!(example.contains("PORT=3000\n"), "{example}");
        }
    }

    /// Every scaffolded app gets its OWN key. A shared placeholder is a signing
    /// key anybody can read in this repository, which is not a secret at all.
    #[test]
    fn each_app_gets_its_own_app_key() {
        let first = env_file("one", "sqlite");
        let second = env_file("two", "sqlite");
        let key_of = |body: &str| {
            crate::envfile::read_env_value(body, "APP_KEY").expect("APP_KEY must be written")
        };
        let a = key_of(&first);
        let b = key_of(&second);
        assert_ne!(a, b, "two apps must not share a signing key");
        assert_ne!(a, PLACEHOLDER_APP_KEY, "the placeholder is not a key");
        assert!(a.len() >= 32, "key looks too short: {} chars", a.len());
    }

    /// `bin/server.ts` for api/web template uses `createHyperServerFactory()`
    /// from `@c9up/ream/bootstrap` rather than hand-rolling the platform
    /// suffix table and napi require — eliminates ~25 lines of per-app
    /// duplication.
    #[test]
    fn api_template_uses_bootstrap_factory() {
        let root = unique_root("api-template");
        write_api_template(&root, "demo").unwrap();
        let bin = fs::read_to_string(root.join("bin/server.ts")).unwrap();
        assert!(
            bin.contains("createHyperServerFactory"),
            "bin/server.ts must call createHyperServerFactory() — got:\n{}",
            bin
        );
        assert!(
            !bin.contains("createRequire"),
            "bin/server.ts must not hand-roll napi loading anymore"
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// The block a kernel passes to `<call>([` ... `])`, or "" when it has none.
    fn stack<'a>(kernel: &'a str, call: &str) -> &'a str {
        kernel
            .find(&format!("{call}(["))
            .and_then(|start| {
                kernel[start..]
                    .find("])")
                    .map(|end| &kernel[start..start + end])
            })
            .unwrap_or("")
    }

    /// The web template must pre-wire the session/cookie auth kit: a kernel
    /// registering the body parser, the session, blackhole and silent auth, a
    /// session-first `config/auth.ts`, signed-CSRF `config/blackhole.ts`, a
    /// cookie `config/session.ts`, and the refusing `auth` middleware.
    #[test]
    fn web_template_prewires_session_auth() {
        let root = unique_root("web-template");
        write_web_template(&root, "demo").unwrap();

        let kernel = fs::read_to_string(root.join("start/kernel.ts")).unwrap();
        let router_stack = stack(&kernel, "router.use");
        for entry in [
            "@c9up/ream/bodyparser_middleware",
            "@c9up/ream/session_middleware",
            "@c9up/blackhole/middleware",
            "@c9up/warden/silent-auth",
        ] {
            assert!(
                router_stack.contains(&format!("() => import('{entry}')")),
                "web kernel must register {entry} in router.use([...]) — got:\n{kernel}"
            );
        }
        // CSRF reads the token out of a form post, so it cannot run before the
        // body has been parsed.
        assert!(
            router_stack.find("bodyparser_middleware") < router_stack.find("blackhole/middleware"),
            "the body parser must run before CSRF — got:\n{kernel}"
        );
        // The session has to exist before silent auth reads a user from it,
        // and before CSRF binds its token to it.
        assert!(
            router_stack.find("session_middleware") < router_stack.find("silent-auth")
                && router_stack.find("session_middleware")
                    < router_stack.find("blackhole/middleware"),
            "the session must run before silent auth and CSRF — got:\n{kernel}"
        );

        let session = fs::read_to_string(root.join("config/session.ts")).unwrap();
        assert!(
            session.contains("store: 'cookie'")
                && session.contains("secret: env.get('APP_KEY').release()"),
            "config/session.ts must sign the cookie store with the released APP_KEY — got:\n{session}"
        );

        let auth = fs::read_to_string(root.join("config/auth.ts")).unwrap();
        assert!(
            auth.contains("defaultStrategy: 'session'") && auth.contains("findUser"),
            "config/auth.ts must default to the session strategy — got:\n{}",
            auth
        );

        let bh = fs::read_to_string(root.join("config/blackhole.ts")).unwrap();
        assert!(
            bh.contains("csrf") && bh.contains("secret: env.get('APP_KEY').release()"),
            "config/blackhole.ts must enable signed CSRF with a secret — got:\n{}",
            bh
        );

        assert!(
            root.join("app/middleware/auth_middleware.ts").exists(),
            "web template must write the auth middleware"
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// The global middleware only reads who is signed in, under its own
    /// name; `auth_middleware` / `AuthMiddleware` is the one that refuses, and
    /// it is a NAMED middleware, attached to the routes that need a user.
    ///
    /// A hand-written global `AuthMiddleware` filled `ctx.auth` without the
    /// guard that vouched for the user, so `.guard('session')` refused every
    /// signed-in request, and its name made every route look protected.
    #[test]
    fn web_auth_is_silent_globally_and_refusing_by_name() {
        let root = unique_root("web-auth");
        write_web_template(&root, "demo").unwrap();
        let kernel = fs::read_to_string(root.join("start/kernel.ts")).unwrap();

        // Warden's silent auth puts its authenticator on `ctx.auth`, which
        // records `authenticatedViaGuard`.
        assert!(
            stack(&kernel, "router.use").contains("() => import('@c9up/warden/silent-auth')"),
            "{kernel}"
        );
        // The refusing middleware is not global.
        assert!(
            !stack(&kernel, "router.use").contains("auth_middleware")
                && !stack(&kernel, "server.use").contains("auth_middleware"),
            "auth_middleware refuses: it must not run on every route — got:\n{kernel}"
        );
        let named = kernel
            .find("export const middleware = router.named({")
            .map(|start| &kernel[start..])
            .unwrap_or("");
        assert!(
            named.contains("auth: () => import('#middleware/auth_middleware.js'),"),
            "the refusing middleware is the named `auth` one — got:\n{kernel}"
        );

        let middleware =
            fs::read_to_string(root.join("app/middleware/auth_middleware.ts")).unwrap();
        assert!(
            middleware.contains("export default class AuthMiddleware"),
            "{middleware}"
        );
        // It refuses through warden's authenticator with the guards asked
        // for, and answers 401 itself when no authenticator is there.
        assert!(
            middleware.contains(
                "await ctx.auth.authenticateUsing(options.guards, { loginRoute: this.redirectTo })"
            ),
            "{middleware}"
        );
        assert!(
            middleware.contains("typeof ctx.auth.authenticateUsing !== 'function'")
                && middleware.contains(".status(401)")
                && middleware.contains("E_UNAUTHORIZED_ACCESS"),
            "{middleware}"
        );
        // `next()` only after the authentication succeeded: the refusal path
        // returns before it, and nothing fills `ctx.auth` by hand.
        let refusal = middleware.find("return\n").unwrap();
        let next = middleware.find("await next()").unwrap();
        assert!(refusal < next, "{middleware}");
        assert_eq!(
            middleware.matches("await next()").count(),
            1,
            "{middleware}"
        );
        assert!(!middleware.contains("ctx.auth = "), "{middleware}");
        let _ = fs::remove_dir_all(&root);
    }

    /// Blackhole in its two halves, as `ream configure @c9up/blackhole`
    /// mounts it: the server half sees a request no route matches (whose 404
    /// is raised before any router middleware runs), so that response carries
    /// the protective headers and the rate limit counts it; the router half
    /// runs CSRF after the body parser.
    #[test]
    fn http_templates_mount_both_halves_of_blackhole() {
        for template in ["api", "web"] {
            let root = unique_root(&format!("blackhole-{template}"));
            if template == "api" {
                write_api_template(&root, "demo").unwrap();
            } else {
                write_web_template(&root, "demo").unwrap();
            }
            let kernel = fs::read_to_string(root.join("start/kernel.ts")).unwrap();
            assert!(
                kernel.contains("import server from '@c9up/ream/services/server'"),
                "{template}: {kernel}"
            );
            assert!(
                stack(&kernel, "server.use")
                    .contains("() => import('@c9up/blackhole/server_middleware')"),
                "{template}: the server half must be on the server tier — got:\n{kernel}"
            );
            let router_stack = stack(&kernel, "router.use");
            assert!(
                router_stack.contains("() => import('@c9up/blackhole/middleware')"),
                "{template}: the router half must be on the router tier — got:\n{kernel}"
            );
            assert!(
                router_stack.find("bodyparser_middleware")
                    < router_stack.find("blackhole/middleware"),
                "{template}: {kernel}"
            );
            assert!(
                reamrc(template).contains("() => import('@c9up/blackhole/provider'),"),
                "{template}: {}",
                reamrc(template)
            );
            assert!(
                package_json("demo", template).contains("\"@c9up/blackhole\": \"^0.1.29\""),
                "{template}: {}",
                package_json("demo", template)
            );
            let _ = fs::remove_dir_all(&root);
        }
        // The templates that serve no HTTP from the rc file do not carry it.
        for template in ["slim", "microservice"] {
            assert!(
                !package_json("demo", template).contains("@c9up/blackhole"),
                "{template}"
            );
            assert!(!reamrc(template).contains("blackhole"), "{template}");
        }
    }

    /// Every file the env loader reads as a local override, and the keys the
    /// CLI writes or asks for, stay out of git; `.env.example` and the shared
    /// `.env.<NODE_ENV>` defaults are committed. Checked by git itself.
    #[test]
    fn the_gitignore_keeps_the_secrets_out() {
        let root = unique_root("gitignore");
        fs::write(root.join(".gitignore"), GITIGNORE).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&root)
                .output()
                .expect("run git")
        };
        assert!(git(&["init", "-q", "."]).status.success());
        let ignored = |path: &str| git(&["check-ignore", "-q", path]).status.success();
        for secret in [
            ".env",
            ".env.local",
            ".env.production.local",
            ".env.development.local",
            ".env.test.local",
            "robledo.key",
            "release.keystore",
            "android/release.keystore",
        ] {
            assert!(ignored(secret), "{secret} must be ignored");
        }
        for committed in [".env.example", ".env.production", "start/env.ts"] {
            assert!(!ignored(committed), "{committed} must be committed");
        }
        let _ = fs::remove_dir_all(&root);
    }

    /// The api template's protective headers, as the upstream API kit sets
    /// them: X-Frame DENY, HSTS, nosniff, CSRF and CSP off (a token API serves
    /// no HTML), and a CORS policy that allows no origin until one is listed.
    #[test]
    fn api_template_config_hardens_a_json_api() {
        let root = unique_root("api-blackhole-config");
        write_api_template(&root, "demo").unwrap();
        let config = fs::read_to_string(root.join("config/blackhole.ts")).unwrap();
        for line in [
            "import { defineConfig } from '@c9up/blackhole/config'",
            "csrf: false,",
            "csp: { enabled: false },",
            "xFrame: { enabled: true, action: 'DENY' },",
            "hsts: { enabled: true, maxAge: '180 days' },",
            "contentTypeSniffing: { enabled: true },",
            "origin: [],",
            "credentials: true,",
        ] {
            assert!(config.contains(line), "missing `{line}` in:\n{config}");
        }
        // With CSRF off nothing is signed: the key stays out of this file.
        assert!(!config.contains("APP_KEY"), "{config}");
        let _ = fs::remove_dir_all(&root);
    }

    /// Audit 2026-06-13: the slim template wrote its entry at `app.ts`, but the
    /// shared scripts (`ream dev` → `tsx watch bin/server.ts`, `ream start` →
    /// `node dist/bin/server.js`) target bin/server.ts — so a fresh slim project
    /// could not boot. The entry must live at bin/server.ts.
    #[test]
    fn slim_template_entry_is_bin_server() {
        let root = unique_root("slim-template");
        write_slim_template(&root, "demo").unwrap();
        let bin = fs::read_to_string(root.join("bin/server.ts")).unwrap();
        assert!(
            bin.contains("createHyperServerFactory"),
            "slim bin/server.ts must bootstrap the server — got:\n{}",
            bin
        );
        assert!(
            !root.join("app.ts").exists(),
            "slim must not write app.ts (ream dev/start target bin/server.ts)"
        );
        let _ = fs::remove_dir_all(&root);
    }

    const TEMPLATES: [&str; 4] = ["api", "web", "microservice", "slim"];

    #[test]
    fn a_flag_value_is_taken_as_given() {
        assert_eq!(
            choose("template", &TEMPLATES, Some("slim"), false).unwrap(),
            "slim"
        );
    }

    #[test]
    fn yes_takes_the_first_option_without_a_terminal() {
        // The whole point of --yes: no prompt, so no TTY needed.
        assert_eq!(choose("template", &TEMPLATES, None, true).unwrap(), "api");
    }

    #[test]
    fn an_unknown_flag_value_names_what_was_allowed() {
        let error = validate("template", &TEMPLATES, Some("rails")).unwrap_err();
        assert!(error.contains("Unknown --template 'rails'"));
        assert!(error.contains("api, web, microservice, slim"));
    }

    #[test]
    fn a_valid_flag_value_passes_validation() {
        assert!(validate("template", &TEMPLATES, Some("web")).is_ok());
        assert!(validate("template", &TEMPLATES, None).is_ok());
    }
}
