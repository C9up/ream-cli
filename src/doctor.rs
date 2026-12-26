//! Doctor — environment health checks (pure Rust, instant).

use std::path::Path;
use std::process::Command;

struct Check {
    name: &'static str,
    status: Status,
    message: String,
    fix: Option<String>,
}

enum Status {
    Pass,
    Warn,
    Fail,
}

pub fn run() -> Result<(), String> {
    println!("\n  {}\n", crate::ui::paint("Ream Doctor", crate::ui::BOLD));

    let checks = vec![
        check_node_version(),
        check_pnpm(),
        check_env_file(),
        check_reamrc(),
        check_package_json(),
        check_tsconfig(),
        check_hot_reload(),
        check_ts_loader(),
    ];

    let mut passed = 0;
    let mut warns = 0;
    let mut fails = 0;

    for check in &checks {
        let icon = match check.status {
            Status::Pass => {
                passed += 1;
                crate::ui::paint("[OK]", crate::ui::GREEN)
            }
            Status::Warn => {
                warns += 1;
                crate::ui::paint("[!!]", crate::ui::YELLOW)
            }
            Status::Fail => {
                fails += 1;
                crate::ui::paint("[XX]", crate::ui::RED)
            }
        };
        println!("  {} {}: {}", icon, check.name, check.message);
        if let Some(ref fix) = check.fix {
            println!(
                "      {} {}",
                crate::ui::paint("Fix:", crate::ui::CYAN),
                fix
            );
        }
    }

    println!(
        "\n  {} passed, {} warnings, {} failed\n",
        crate::ui::paint(&passed.to_string(), crate::ui::GREEN),
        crate::ui::paint(&warns.to_string(), crate::ui::YELLOW),
        crate::ui::paint(&fails.to_string(), crate::ui::RED)
    );

    if fails > 0 {
        Err(format!("{} check(s) failed", fails))
    } else {
        Ok(())
    }
}

fn check_node_version() -> Check {
    match Command::new("node").arg("--version").output() {
        // Gate on exit status (mirrors commands.rs): a broken node shim that
        // exits non-zero with empty stdout would otherwise parse major=0 and
        // report a confusing Fail with an empty version string (audit 2026-06-13).
        Ok(output) if output.status.success() => {
            let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let major: u32 = version
                .trim_start_matches('v')
                .split('.')
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            if major >= 24 {
                Check {
                    name: "Node.js",
                    status: Status::Pass,
                    message: format!("{} (>= 24 required)", version),
                    fix: None,
                }
            } else if major >= 20 {
                Check {
                    name: "Node.js",
                    status: Status::Warn,
                    message: format!("{} — Node.js 24+ recommended", version),
                    fix: Some("Install Node.js 24 LTS".to_string()),
                }
            } else {
                Check {
                    name: "Node.js",
                    status: Status::Fail,
                    message: format!("{} — Node.js 24+ required", version),
                    fix: Some("Install Node.js 24 LTS: https://nodejs.org/".to_string()),
                }
            }
        }
        Ok(_) => Check {
            name: "Node.js",
            status: Status::Fail,
            message: "`node --version` exited non-zero — check your Node install or shim"
                .to_string(),
            fix: Some("Install Node.js 24 LTS: https://nodejs.org/".to_string()),
        },
        Err(_) => Check {
            name: "Node.js",
            status: Status::Fail,
            message: "not found".to_string(),
            fix: Some("Install Node.js 24 LTS: https://nodejs.org/".to_string()),
        },
    }
}

/// Gate on the exit status, the way the Node check above does.
///
/// Reading stdout whatever the status meant a shim that exits non-zero with
/// nothing on stdout reported `[OK] pnpm:` — a pass, with a blank version where
/// the number goes. The same gap was closed for Node after an audit; the two
/// checks sit three lines apart and only one of them was corrected.
fn check_pnpm() -> Check {
    let output = crate::tools::command("pnpm").arg("--version").output();
    let reported = output
        .as_ref()
        .ok()
        .map(|out| (out.status.success(), String::from_utf8_lossy(&out.stdout)));
    pnpm_check(reported.as_ref().map(|(ok, out)| (*ok, out.trim())))
}

/// What `pnpm --version` reported, read as a check.
///
/// `None` is "no such binary"; the flag is the exit status and the string is
/// what came back on stdout. Split from the spawn so every branch is reachable
/// from a test — the failing ones are exactly the branches a developer machine
/// with a working pnpm never takes.
fn pnpm_check(reported: Option<(bool, &str)>) -> Check {
    const NAME: &str = "pnpm";
    const FIX: &str = "Install: npm install -g pnpm";
    let (succeeded, version) = match reported {
        None => {
            return Check {
                name: NAME,
                status: Status::Warn,
                message: "not found".to_string(),
                fix: Some(FIX.to_string()),
            }
        }
        Some(pair) => pair,
    };
    if !succeeded {
        return Check {
            name: NAME,
            status: Status::Warn,
            message: "`pnpm --version` exited non-zero — check your pnpm install or shim"
                .to_string(),
            fix: Some(FIX.to_string()),
        };
    }
    if version.is_empty() {
        return Check {
            name: NAME,
            status: Status::Warn,
            message: "`pnpm --version` printed nothing — check your pnpm install or shim"
                .to_string(),
            fix: Some(FIX.to_string()),
        };
    }
    Check {
        name: NAME,
        status: Status::Pass,
        message: version.to_string(),
        fix: None,
    }
}

fn check_env_file() -> Check {
    if Path::new(".env").exists() {
        Check {
            name: ".env",
            status: Status::Pass,
            message: "found".to_string(),
            fix: None,
        }
    } else {
        Check {
            name: ".env",
            status: Status::Warn,
            message: "not found".to_string(),
            fix: Some("Create a .env file".to_string()),
        }
    }
}

fn check_reamrc() -> Check {
    if Path::new("reamrc.ts").exists() {
        Check {
            name: "reamrc.ts",
            status: Status::Pass,
            message: "found (framework mode)".to_string(),
            fix: None,
        }
    } else {
        Check {
            name: "reamrc.ts",
            status: Status::Warn,
            message: "not found (toolkit mode)".to_string(),
            fix: None,
        }
    }
}

fn check_package_json() -> Check {
    if !Path::new("package.json").exists() {
        return Check {
            name: "package.json",
            status: Status::Fail,
            message: "not found".to_string(),
            fix: Some("Run: pnpm init".to_string()),
        };
    }
    match std::fs::read_to_string("package.json") {
        Ok(content) => {
            if content.contains("@c9up/ream") {
                Check {
                    name: "package.json",
                    status: Status::Pass,
                    message: "@c9up/ream found".to_string(),
                    fix: None,
                }
            } else {
                Check {
                    name: "package.json",
                    status: Status::Warn,
                    message: "@c9up/ream not in dependencies".to_string(),
                    fix: Some("Run: pnpm add @c9up/ream".to_string()),
                }
            }
        }
        Err(_) => Check {
            name: "package.json",
            status: Status::Fail,
            message: "unreadable".to_string(),
            fix: None,
        },
    }
}

/// The boundaries glob that matches THIS project's layout.
///
/// Suggesting the wrong one is worse than suggesting nothing: boundaries that
/// match no file give the loader nothing to swap, so every change still
/// restarts the server, and the check then passes because a boundary is
/// declared. A flat `app/controllers` and a modular
/// `app/modules/*/controllers` are both conventional here, so the answer is
/// read from disk rather than assumed.
fn boundaries_suggestion(root: &Path) -> String {
    let mut globs: Vec<&str> = Vec::new();
    if root.join("app/controllers").is_dir() {
        globs.push("./app/controllers/**/*.ts");
    }
    if root.join("app/middleware").is_dir() {
        globs.push("./app/middleware/*.ts");
    }
    if root.join("app/modules").is_dir() {
        // One directory per bounded context; the glob covers every module
        // without naming them, so a new module needs no edit here.
        globs.push("./app/modules/*/controllers/*.ts");
        globs.push("./app/modules/*/middleware/*.ts");
    }
    if globs.is_empty() {
        return r#""hotHook": { "boundaries": [ ... ] } - the ENTRY points your routes import lazily"#
            .to_string();
    }
    let list = globs
        .iter()
        .map(|g| format!("\"{g}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!(r#""hotHook": {{ "boundaries": [{list}] }}"#)
}

/// Does `ream dev` swap a changed module, or reload the server on every save?
///
/// `dev` always loads `@c9up/ream/hot`; what decides is whether package.json
/// declares `hotHook.boundaries`. Without them every change walks up to a
/// module nobody re-imports and becomes a full reload, which LOOKS like it is
/// working, so nothing would say so.
fn check_hot_reload() -> Check {
    check_hot_reload_at(Path::new("."))
}

/// Rooted for the same reason as [`check_ts_loader_at`].
fn check_hot_reload_at(root: &Path) -> Check {
    let declared = std::fs::read_to_string(root.join("package.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok());
    let boundaries = declared
        .as_ref()
        .and_then(|v| v.get("hotHook"))
        .and_then(|v| v.get("boundaries"))
        .and_then(|v| v.as_array());

    match boundaries {
        Some(list) if !list.is_empty() => Check {
            name: "hot reload",
            status: Status::Pass,
            message: format!(
                "{} boundar{} declared — ream dev swaps a module instead of restarting",
                list.len(),
                if list.len() == 1 { "y" } else { "ies" }
            ),
            fix: None,
        },
        // The loader is always loaded now, so the question is no longer
        // whether hot reloading is available but whether anything is allowed to
        // be swapped. With no boundary every change walks up to a module
        // nobody re-imports and becomes a full reload — a working server that
        // restarts on every save, which is what this used to be silent about.
        _ => Check {
            name: "hot reload",
            status: Status::Warn,
            message: "no hotHook.boundaries — every change restarts the server".to_string(),
            fix: Some(format!(
                "Add to package.json: {} - ENTRY points only (a service needs no glob: it is swapped with the controller that imports it), and import controllers lazily, [() => import(...), 'method'], or each change to them restarts the server",
                boundaries_suggestion(root)
            )),
        },
    }
}

fn check_tsconfig() -> Check {
    if !Path::new("tsconfig.json").exists() {
        return Check {
            name: "tsconfig.json",
            status: Status::Warn,
            message: "not found".to_string(),
            fix: Some("Create tsconfig.json".to_string()),
        };
    }
    match std::fs::read_to_string("tsconfig.json") {
        Ok(content) => {
            let uncommented: String = content
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            let has_decorators = uncommented.contains("experimentalDecorators");
            let has_metadata = uncommented.contains("emitDecoratorMetadata");
            // The scaffolded app inherits decorators from the framework base
            // (`extends: @c9up/ream/tsconfig.app.json`) rather than re-declaring
            // them, so an `extends` onto the ream base satisfies the check too.
            let extends_ream_base = uncommented.contains("@c9up/ream/tsconfig");
            if (has_decorators && has_metadata) || extends_ream_base {
                Check {
                    name: "tsconfig.json",
                    status: Status::Pass,
                    message: "decorators enabled".to_string(),
                    fix: None,
                }
            } else {
                Check {
                    name: "tsconfig.json",
                    status: Status::Warn,
                    message: "missing decorator config".to_string(),
                    fix: Some("Add experimentalDecorators and emitDecoratorMetadata".to_string()),
                }
            }
        }
        Err(_) => Check {
            name: "tsconfig.json",
            status: Status::Fail,
            message: "unreadable".to_string(),
            fix: None,
        },
    }
}

/// The TypeScript loader every app-booting command spawns Node with.
///
/// `ream dev`, `build`, `inspect` and `schedule:list` all run
/// `node --import @swc-node/register/esm-register`, resolved from the PROJECT's
/// node_modules — the CLI is a Rust binary and carries no JS dependencies of
/// its own. Without it those four commands die on Node's raw
/// `ERR_MODULE_NOT_FOUND` while the generators still work, so a project can
/// look healthy while two thirds of the CLI is unusable. That is the gap this
/// check exists to close.
fn check_ts_loader() -> Check {
    check_ts_loader_at(Path::new("."))
}

/// Rooted so a test can point it at a fixture instead of changing the process
/// working directory, which the whole test binary shares.
fn check_ts_loader_at(root: &Path) -> Check {
    const NAME: &str = "@swc-node/register";
    if crate::tools::find_package(root, "@swc-node/register").is_some() {
        if let Some(version) = crate::commands::unsupported_typescript(root) {
            return Check {
                name: NAME,
                status: Status::Fail,
                message: format!("does not work with TypeScript {version}"),
                fix: Some(format!(
                    "Run `{}`",
                    crate::commands::TYPESCRIPT_SIDE_BY_SIDE
                )),
            };
        }
        return Check {
            name: NAME,
            status: Status::Pass,
            message: "TypeScript loader present".to_string(),
            fix: None,
        };
    }
    // Declared but not installed is a different sentence: the manifest is right
    // and the tree is stale, so `pnpm install` is the fix, not `pnpm add`.
    let declared = std::fs::read_to_string(root.join("package.json"))
        .map(|c| c.contains("@swc-node/register"))
        .unwrap_or(false);
    if declared {
        return Check {
            name: NAME,
            status: Status::Fail,
            message: "declared but not installed".to_string(),
            fix: Some("Run `pnpm install`".to_string()),
        };
    }
    Check {
        name: NAME,
        status: Status::Fail,
        message: "missing — `ream dev`, `build`, `console`, `test`, `inspect`, `repl`, \
                  `migration:*` and `schedule:*` cannot run"
            .to_string(),
        fix: Some("Run `pnpm add -D @swc-node/register`".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_check_node_version() {
        let check = check_node_version();
        // Should at least not crash
        assert!(!check.message.is_empty());
    }

    /// A broken shim must not read as a healthy pnpm.
    ///
    /// Reading stdout without looking at the exit status, `[OK] pnpm:` was
    /// printed with nothing after the colon — the check said the tool is fine
    /// and named no version at all.
    #[test]
    fn a_pnpm_that_fails_is_not_reported_as_present() {
        let broken = pnpm_check(Some((false, "")));
        assert!(matches!(broken.status, Status::Warn));
        assert!(
            broken.message.contains("exited non-zero"),
            "{}",
            broken.message
        );
        assert!(broken.fix.is_some());

        let silent = pnpm_check(Some((true, "")));
        assert!(matches!(silent.status, Status::Warn));
        assert!(
            silent.message.contains("printed nothing"),
            "{}",
            silent.message
        );

        let absent = pnpm_check(None);
        assert!(matches!(absent.status, Status::Warn));
        assert_eq!(absent.message, "not found");

        let healthy = pnpm_check(Some((true, "10.6.2")));
        assert!(matches!(healthy.status, Status::Pass));
        assert_eq!(healthy.message, "10.6.2");
        assert!(healthy.fix.is_none());
    }

    /// A unique directory under the system temp dir. No `tempfile` dependency:
    /// the CLI ships none and this is the only test that needs a fixture tree.
    fn fixture(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ream-doctor-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("fixture dir");
        dir
    }

    #[test]
    fn ts_loader_passes_when_installed() {
        let dir = fixture("installed");
        std::fs::create_dir_all(dir.join("node_modules/@swc-node/register")).unwrap();
        let check = check_ts_loader_at(&dir);
        assert!(matches!(check.status, Status::Pass));
        assert!(check.fix.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ts_loader_fails_when_absent_and_says_what_to_install() {
        let dir = fixture("absent");
        std::fs::write(dir.join("package.json"), r#"{"name":"app"}"#).unwrap();
        let check = check_ts_loader_at(&dir);
        assert!(matches!(check.status, Status::Fail));
        // Without this, `doctor` reports a healthy project while `ream dev`
        // dies on ERR_MODULE_NOT_FOUND — the case this check exists for.
        assert!(check
            .fix
            .unwrap()
            .contains("pnpm add -D @swc-node/register"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ts_loader_tells_a_stale_tree_to_install_not_to_add() {
        let dir = fixture("declared");
        std::fs::write(
            dir.join("package.json"),
            r#"{"devDependencies":{"@swc-node/register":"^0.9.0"}}"#,
        )
        .unwrap();
        let check = check_ts_loader_at(&dir);
        assert!(matches!(check.status, Status::Fail));
        assert_eq!(check.fix.as_deref(), Some("Run `pnpm install`"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn hot_reload_passes_and_counts_the_declared_boundaries() {
        let dir = fixture("hot-declared");
        std::fs::write(
            dir.join("package.json"),
            r#"{"hotHook":{"boundaries":["./app/controllers/**/*.ts","./app/middleware/*.ts"]}}"#,
        )
        .unwrap();
        let check = check_hot_reload_at(&dir);
        assert!(matches!(check.status, Status::Pass));
        assert!(
            check.message.starts_with("2 boundaries declared"),
            "{}",
            check.message
        );
        assert!(check.fix.is_none());

        std::fs::write(
            dir.join("package.json"),
            r#"{"hotHook":{"boundaries":["./app/controllers/**/*.ts"]}}"#,
        )
        .unwrap();
        let single = check_hot_reload_at(&dir);
        assert!(
            single.message.starts_with("1 boundary declared"),
            "{}",
            single.message
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// No block, and an empty list, both mean every save restarts the server.
    /// A working server hides that, so the check is the only thing that says it.
    #[test]
    fn hot_reload_warns_when_no_boundary_is_declared() {
        let dir = fixture("hot-missing");
        for manifest in [
            r#"{"name":"app"}"#,
            r#"{"hotHook":{}}"#,
            r#"{"hotHook":{"boundaries":[]}}"#,
        ] {
            std::fs::write(dir.join("package.json"), manifest).unwrap();
            let check = check_hot_reload_at(&dir);
            assert!(matches!(check.status, Status::Warn), "{manifest}");
            assert_eq!(
                check.message, "no hotHook.boundaries — every change restarts the server",
                "{manifest}"
            );
            assert!(check.fix.is_some(), "{manifest}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The advice names the globs of the folders this project has, and only
    /// those: a glob that matches nothing leaves the loader nothing to swap.
    #[test]
    fn hot_reload_advice_matches_the_project_layout() {
        let dir = fixture("hot-advice");
        std::fs::write(dir.join("package.json"), r#"{"name":"app"}"#).unwrap();

        let bare = check_hot_reload_at(&dir).fix.unwrap();
        assert!(
            bare.contains(r#""hotHook": { "boundaries": [ ... ] } - the ENTRY points your routes import lazily"#),
            "{bare}"
        );
        assert!(!bare.contains("./app/"), "{bare}");

        std::fs::create_dir_all(dir.join("app/controllers")).unwrap();
        std::fs::create_dir_all(dir.join("app/modules")).unwrap();
        let fix = check_hot_reload_at(&dir).fix.unwrap();
        assert!(
            fix.starts_with(
                r#"Add to package.json: "hotHook": { "boundaries": ["./app/controllers/**/*.ts", "./app/modules/*/controllers/*.ts", "./app/modules/*/middleware/*.ts"] }"#
            ),
            "{fix}"
        );
        // No app/middleware here, so no glob for it.
        assert!(!fix.contains("\"./app/middleware/*.ts\""), "{fix}");
        // Entries only, and the static import that turns a swap into a restart.
        assert!(
            fix.contains(
                "a service needs no glob: it is swapped with the controller that imports it"
            ),
            "{fix}"
        );
        assert!(fix.contains("[() => import(...), 'method']"), "{fix}");
        assert!(
            fix.contains("or each change to them restarts the server"),
            "{fix}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
