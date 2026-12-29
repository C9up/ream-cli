//! `ream android:build` and `ream android:run` — the app's Android build.
//!
//! AdonisJS has no counterpart (its assembler builds servers); the reference
//! is Expo. This does what `expo prebuild`, `expo run:android` and EAS Build
//! do, from the project's `reamrc.ts`:
//!
//! - the Android project is generated into `.ream/android` from the `mobile`
//!   config (name, id, version, icon, permissions, signing) and from the
//!   native parts its dependencies declare (`reamNative` in their
//!   package.json: platform sources, Android libraries, CMake, JSI
//!   installers, Rust crates). It is regenerated on every run and never
//!   committed. The app runs on orbit's own Hermes host (`JsHost`,
//!   `OrbitActivity`): no React Native;
//! - the app's JS is bundled by the app's esbuild (`.ream/bundle.mjs`) and
//!   compiled to Hermes bytecode by `hermesc` (from `hermes-compiler`, which
//!   @c9up/orbit depends on) into the APK's `orbit.hbc`;
//! - the Rust crates are cross-compiled for the phone's ABIs with the NDK's
//!   linker, found from the environment or the SDK;
//! - Gradle builds and signs it: release builds with the app's keystore
//!   (passwords from the environment), debug builds with the standard debug
//!   key;
//! - `android:run` installs it over adb and starts it; a debug build loads its
//!   JS from the server `android:run` keeps (`bundle.mjs serve`), which
//!   rebuilds on every saved change and starts the app again, without
//!   reinstalling it, and shows the app's logs with the sources' lines.

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;

use base64::Engine;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::tools::find_package;

// ---------------------------------------------------------------- config

const ABIS: [&str; 4] = ["arm64-v8a", "x86_64", "armeabi-v7a", "x86"];
const DEFAULT_ABIS: [&str; 2] = ["arm64-v8a", "x86_64"];
const MIN_SDK: u32 = 24;

#[derive(Debug, PartialEq)]
pub struct Signing {
    pub keystore: PathBuf,
    pub alias: String,
}

/// Over-the-air updates (@c9up/robledo): where the app asks, the key it
/// checks updates against, and where `android:publish` writes them.
#[derive(Debug, PartialEq)]
pub struct Updates {
    pub url: String,
    pub public_key: String,
    pub directory: PathBuf,
}

#[derive(Debug, PartialEq)]
pub struct MobileConfig {
    pub name: String,
    pub id: String,
    pub entry: PathBuf,
    pub version: String,
    pub build: u32,
    pub icon: Option<PathBuf>,
    pub permissions: Vec<String>,
    pub abis: Vec<String>,
    pub signing: Option<Signing>,
    pub updates: Option<Updates>,
    /// The app's Tailwind entry for the phone (`mobile.css`); see `styles`.
    pub css: Option<PathBuf>,
    /// A folder of the app copied into the APK's assets (`mobile.assets`):
    /// `asset:` images and orbit-audio's sounds; see `app_assets`.
    pub assets: Option<PathBuf>,
}

fn string(value: &Value, key: &str) -> Result<Option<String>, String> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("mobile.{key} must be a string")),
    }
}

fn required(value: &Value, key: &str) -> Result<String, String> {
    string(value, key)?
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("mobile.{key} is required in reamrc.ts"))
}

/// A Java package name: dot-separated, each part a letter then letters,
/// digits or underscores. Android also refuses a single part.
fn valid_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('.').collect();
    parts.len() >= 2
        && parts.iter().all(|part| {
            let mut chars = part.chars();
            chars.next().is_some_and(|c| c.is_ascii_alphabetic())
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

/// `CAMERA` → `android.permission.CAMERA`; a dotted name is kept as given.
fn permission(name: &str) -> Result<String, String> {
    let ok = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
    if !ok {
        return Err(format!(
            "mobile.android.permissions: {name:?} is not a permission name"
        ));
    }
    Ok(if name.contains('.') {
        name.to_string()
    } else {
        format!("android.permission.{name}")
    })
}

/// Read `mobile` from the rc file's JSON (see `read_config`).
pub fn parse_config(rc: &Value, root: &Path) -> Result<MobileConfig, String> {
    let mobile = rc
        .get("mobile")
        .filter(|m| m.is_object())
        .ok_or("reamrc.ts has no `mobile` block: add one with at least name, id and entry")?;
    let name = required(mobile, "name")?;
    let id = required(mobile, "id")?;
    if !valid_id(&id) {
        return Err(format!(
            "mobile.id {id:?} is not an application id: dot-separated parts, each starting with a letter (com.example.app)"
        ));
    }
    let entry = PathBuf::from(required(mobile, "entry")?);
    if !root.join(&entry).is_file() {
        return Err(format!("mobile.entry {} does not exist", entry.display()));
    }
    let version = string(mobile, "version")?.unwrap_or_else(|| "1.0.0".to_string());
    let build = match mobile.get("build") {
        None | Some(Value::Null) => 1,
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=2_100_000_000).contains(n))
            .map(|n| n as u32)
            .ok_or("mobile.build must be a whole number from 1 (Android's versionCode)")?,
    };
    let icon = string(mobile, "icon")?.map(PathBuf::from);
    if let Some(icon) = &icon {
        if icon.extension().and_then(|e| e.to_str()) != Some("png") || !root.join(icon).is_file() {
            return Err(format!(
                "mobile.icon {} must be an existing PNG file",
                icon.display()
            ));
        }
    }
    let android = mobile.get("android").cloned().unwrap_or(Value::Null);
    let permissions = match android.get("permissions") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|p| {
                p.as_str()
                    .ok_or_else(|| {
                        format!("mobile.android.permissions: {p} is not a permission name")
                    })
                    .and_then(permission)
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err("mobile.android.permissions must be an array of names".into()),
    };
    let abis = match android.get("abis") {
        None | Some(Value::Null) => DEFAULT_ABIS.iter().map(|s| (*s).to_string()).collect(),
        Some(Value::Array(items)) => {
            let mut abis = Vec::new();
            for item in items {
                let abi = item.as_str().filter(|a| ABIS.contains(a)).ok_or_else(|| {
                    format!(
                        "mobile.android.abis: {item} is not one of {}",
                        ABIS.join(", ")
                    )
                })?;
                if !abis.iter().any(|a| a == abi) {
                    abis.push(abi.to_string());
                }
            }
            if abis.is_empty() {
                return Err("mobile.android.abis is empty".into());
            }
            abis
        }
        Some(_) => return Err("mobile.android.abis must be an array".into()),
    };
    let signing = match android.get("signing") {
        None | Some(Value::Null) => None,
        Some(s) if s.is_object() => Some(Signing {
            keystore: PathBuf::from(
                string(s, "keystore")?.ok_or("mobile.android.signing.keystore is required")?,
            ),
            alias: string(s, "alias")?.ok_or("mobile.android.signing.alias is required")?,
        }),
        Some(_) => return Err("mobile.android.signing must be { keystore, alias }".into()),
    };
    let updates = match mobile.get("updates") {
        None | Some(Value::Null) => None,
        Some(u) if u.is_object() => {
            let url = string(u, "url")?.ok_or("mobile.updates.url is required")?;
            if !update_url_allowed(&url) {
                return Err(format!(
                    "mobile.updates.url {url:?} must be https (plain http only to this computer: localhost, 127.0.0.1, 10.0.2.2)"
                ));
            }
            let public_key = string(u, "publicKey")?
                .ok_or("mobile.updates.publicKey is required (ream generate:update-key)")?;
            let decoded: [u8; 32] = base64::engine::general_purpose::STANDARD
                .decode(public_key.trim())
                .ok()
                .and_then(|bytes| bytes.try_into().ok())
                .ok_or("mobile.updates.publicKey is not a base64 Ed25519 public key (ream generate:update-key prints one)")?;
            if ed25519_dalek::VerifyingKey::from_bytes(&decoded).is_err() {
                return Err("mobile.updates.publicKey is not a valid Ed25519 public key".into());
            }
            let directory =
                PathBuf::from(string(u, "directory")?.unwrap_or_else(|| "robledo".to_string()));
            Some(Updates {
                url: url.trim_end_matches('/').to_string(),
                public_key: public_key.trim().to_string(),
                directory,
            })
        }
        Some(_) => return Err("mobile.updates must be { url, publicKey }".into()),
    };
    let css = string(mobile, "css")?.map(PathBuf::from);
    if let Some(css) = &css {
        if !root.join(css).is_file() {
            return Err(format!("mobile.css {} does not exist", css.display()));
        }
    }
    let assets = string(mobile, "assets")?.map(PathBuf::from);
    if let Some(assets) = &assets {
        if assets.is_absolute()
            || assets
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(format!(
                "mobile.assets {} must be a folder inside the app",
                assets.display()
            ));
        }
        if !root.join(assets).is_dir() {
            return Err(format!(
                "mobile.assets {} is not a folder",
                assets.display()
            ));
        }
    }
    Ok(MobileConfig {
        name,
        id,
        entry,
        version,
        build,
        icon,
        permissions,
        abis,
        signing,
        updates,
        css,
        assets,
    })
}

/// The files ream-cli itself writes in the APK's assets: an app's folder may
/// not hold them.
const OWN_ASSETS: [&str; 2] = ["ream-updates.json", "orbit.hbc"];

/// Copy the app's `mobile.assets` folder into the APK's assets (`dir`), on
/// every run: what is there from an earlier run and not in the folder any
/// more is removed, so the APK holds the folder as it is now. ream-cli's own
/// files (`OWN_ASSETS`) are kept, and a file of the folder that has one of
/// their names is refused rather than written over.
///
/// Android's packager leaves out a name starting with `.` and a folder
/// starting with `_` (aapt's default ignore pattern): a hidden file is
/// skipped, a `_` folder refused, so a missing asset is never a surprise
/// at run time.
///
/// A link, the folder itself included, is followed only to a file or folder
/// of the app: each one is resolved once, the copy reads what it resolved to,
/// and a link out of the app or back to a folder it is in is refused.
fn app_assets(root: &Path, config: &MobileConfig, dir: &Path) -> Result<(), String> {
    let mut files = Vec::new();
    if let Some(assets) = &config.assets {
        let root = root
            .canonicalize()
            .map_err(|e| format!("{}: {e}", root.display()))?;
        let from = root.join(assets);
        let real = resolve_inside(&root, &from, &from)?;
        let mut open = vec![real.clone()];
        collect_assets(&root, &from, Path::new(""), &real, &mut open, &mut files)?;
        if files.iter().any(|(name, _)| name.starts_with(FONTS_DIR)) {
            return Err(format!(
                "mobile.assets: {} is the folder ream-cli writes the app's fonts in: rename it",
                assets.join(FONTS_DIR).display()
            ));
        }
        for own in OWN_ASSETS {
            if files.iter().any(|(name, _)| name == Path::new(own)) {
                return Err(format!(
                    "mobile.assets: {} clashes with the file ream-cli writes in the APK's assets: rename it",
                    assets.join(own).display()
                ));
            }
        }
    }
    let keep: HashSet<PathBuf> = files.iter().map(|(name, _)| name.clone()).collect();
    remove_stale_assets(dir, dir, &keep)?;
    for (name, source) in &files {
        let target = dir.join(name);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        if !same_file_contents(source, &target) {
            std::fs::copy(source, &target).map_err(|e| format!("{}: {e}", source.display()))?;
        }
    }
    Ok(())
}

/// `path` with every link resolved, refused unless it is inside `root`
/// (canonical). `shown` is the path as the app names it, for the message.
fn resolve_inside(root: &Path, path: &Path, shown: &Path) -> Result<PathBuf, String> {
    let real = path
        .canonicalize()
        .map_err(|e| format!("{}: {e}", shown.display()))?;
    if !real.starts_with(root) {
        return Err(format!(
            "mobile.assets: {} resolves to {}, outside the app: a link is followed only to a file or folder of the app",
            shown.display(),
            real.display()
        ));
    }
    Ok(real)
}

/// Every file of the folder `real` (canonical), which the app names
/// `from/relative`: its path in the APK's assets and the canonical file it
/// resolves to, in a stable order. `open` holds the canonical folders being
/// walked, outermost first: a link back to one of them is a cycle.
fn collect_assets(
    root: &Path,
    from: &Path,
    relative: &Path,
    real: &Path,
    open: &mut Vec<PathBuf>,
    files: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<(), String> {
    let dir = from.join(relative);
    let mut entries = std::fs::read_dir(real)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        let label = name.to_string_lossy();
        if label.starts_with('.') {
            continue;
        }
        let path = dir.join(&name);
        // Followed: a link to a file or a folder of the app is copied as what
        // it names.
        let target = resolve_inside(root, &entry.path(), &path)?;
        let meta = std::fs::metadata(&target).map_err(|e| format!("{}: {e}", path.display()))?;
        if meta.is_dir() {
            if label.starts_with('_') {
                return Err(format!(
                    "mobile.assets: Android leaves out a folder whose name starts with _ ({}): rename it",
                    path.display()
                ));
            }
            if open.contains(&target) {
                return Err(format!(
                    "mobile.assets: {} links back to {}, a folder it is in: the copy would never end",
                    path.display(),
                    target.display()
                ));
            }
            open.push(target.clone());
            collect_assets(root, from, &relative.join(&name), &target, open, files)?;
            open.pop();
        } else if meta.is_file() {
            files.push((relative.join(&name), target));
        }
    }
    Ok(())
}

/// Remove from the APK's assets what neither the app's folder nor ream-cli
/// puts there now; a folder left empty goes too.
fn remove_stale_assets(base: &Path, dir: &Path, keep: &HashSet<PathBuf>) -> Result<(), String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let relative = path.strip_prefix(base).unwrap_or(&path).to_path_buf();
        let kind = entry
            .file_type()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if kind.is_dir() && relative == Path::new(FONTS_DIR) {
            // font_assets keeps its own folder.
            continue;
        }
        if kind.is_dir() {
            remove_stale_assets(base, &path, keep)?;
            if std::fs::read_dir(&path).is_ok_and(|mut d| d.next().is_none()) {
                let _ = std::fs::remove_dir(&path);
            }
        } else if !keep.contains(&relative)
            && !OWN_ASSETS.iter().any(|own| relative == Path::new(own))
        {
            std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    Ok(())
}

/// Whether `b` already holds `a`'s bytes: an unchanged file is not copied
/// again, so Gradle sees nothing new to package.
fn same_file_contents(a: &Path, b: &Path) -> bool {
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(ma), Ok(mb)) if ma.len() == mb.len() => {
            matches!((std::fs::read(a), std::fs::read(b)), (Ok(x), Ok(y)) if x == y)
        }
        _ => false,
    }
}

/// An update server over https, or plain http to the computer the phone is
/// plugged into (adb reverse) or an emulator's host. The updates are signed
/// either way; https keeps who asks for what private.
fn update_url_allowed(url: &str) -> bool {
    if url.starts_with("https://") && url.len() > "https://".len() {
        return true;
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let host = rest.split(['/', ':']).next().unwrap_or("");
    matches!(host, "localhost" | "127.0.0.1" | "10.0.2.2")
}

/// The host of a plain-http update URL (one `update_url_allowed` let
/// through), which the app must be allowed to reach in clear.
fn cleartext_update_host(config: &MobileConfig) -> Option<String> {
    let rest = config.updates.as_ref()?.url.strip_prefix("http://")?;
    rest.split(['/', ':']).next().map(str::to_string)
}

/// The rc file's `mobile` block. Node reads it: `reamrc.ts` is TypeScript
/// (see `commands::read_rc`).
pub fn read_config(root: &Path) -> Result<MobileConfig, String> {
    if !root.join("reamrc.ts").exists() {
        return Err("reamrc.ts not found: run this from a ream project".into());
    }
    let output = Command::new("node")
        .current_dir(root)
        .args([
            "--import",
            "@swc-node/register/esm-register",
            "--input-type=module",
            "-e",
            "const rc = (await import('./reamrc.ts')).default; \
             process.stdout.write(JSON.stringify({ mobile: rc?.mobile ?? null }));",
        ])
        .output()
        .map_err(|e| format!("Failed to read reamrc.ts: {e}"))?;
    if !output.status.success() {
        return Err(crate::commands::rc_read_error(
            root,
            &String::from_utf8_lossy(&output.stderr),
        ));
    }
    let rc: Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("reamrc.ts did not yield readable config: {e}"))?;
    parse_config(&rc, root)
}

// ---------------------------------------------------------------- native packages

/// A package's JSI functions (`reamNative.android.jsi[]`): its header, and
/// the `ns::install(jsi::Runtime&)` the app's library calls before the bundle.
#[derive(Debug, Default)]
pub struct JsiInstall {
    pub header: String,
    pub install: String,
}

/// What a dependency declares in `reamNative` (orbit's package.json is the
/// reference): paths are resolved against the package.
#[derive(Debug, Default)]
pub struct NativePackage {
    pub name: String,
    pub version: String,
    /// A static `(Context) -> String?` that picks the JS bundle to launch
    /// (`reamNative.android.bundleProvider`, as `pkg.Class.method`).
    pub bundle_provider: Option<String>,
    /// A static `(Application) -> Unit` the app calls when it starts, before
    /// the JS does (`reamNative.android.initializer`, as
    /// `pkg.Class.method`): where a package's native code gets the app's
    /// `Context` when it has no view or module to receive it.
    pub initializer: Option<String>,
    /// (Cargo.toml, library name)
    pub rust: Vec<(PathBuf, String)>,
    pub java: Option<PathBuf>,
    /// The package's Android library (`reamNative.android.gradle`, a
    /// directory holding a `build.gradle`): the app includes it as the
    /// Gradle project [gradle_project] names and depends on it.
    pub gradle: Option<PathBuf>,
    /// The native modules it registers in orbit's registry
    /// (`reamNative.android.modules`, JS name to Kotlin class), created by
    /// the generated `MainApplication`.
    pub modules: Vec<(String, String)>,
    /// (CMake file, the function that links it into a target)
    pub cmake: Option<(PathBuf, String)>,
    pub jsi: Vec<JsiInstall>,
}

fn package_json(dir: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(dir.join("package.json")).ok()?).ok()
}

fn dependency_names(pkg: &Value) -> Vec<String> {
    let mut names = BTreeSet::new();
    for field in ["dependencies", "peerDependencies", "optionalDependencies"] {
        if let Some(map) = pkg.get(field).and_then(Value::as_object) {
            names.extend(map.keys().cloned());
        }
    }
    names.into_iter().collect()
}

/// A path the package declares, which must stay inside it.
fn inside(root: &Path, relative: &str, what: &str, package: &str) -> Result<PathBuf, String> {
    let relative = Path::new(relative);
    if relative.is_absolute()
        || relative
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!(
            "{package}: reamNative.{what} must be a path inside the package"
        ));
    }
    Ok(root.join(relative))
}

/// A `package.Class.method` a package names for the app to call: written
/// into the generated Kotlin, so nothing but identifiers.
fn static_method(package: &str, what: &str, value: String) -> Result<String, String> {
    let parts: Vec<&str> = value.split('.').collect();
    let identifier = |s: &&str| {
        let mut chars = s.chars();
        chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    if parts.len() < 3 || !parts.iter().all(identifier) {
        return Err(format!(
            "{package}: reamNative.android.{what} {value:?} is not package.Class.method"
        ));
    }
    Ok(value)
}

/// The Gradle project a package's Android library is included as:
/// `@c9up/orbit-clipboard` is `:c9up-orbit-clipboard`. A package's library
/// names orbit's (`project(":c9up-orbit")`) the same way.
pub fn gradle_project(package: &str) -> String {
    format!(":{}", package.trim_start_matches('@').replace('/', "-"))
}

/// A Kotlin class a package names for the app to create: written into the
/// generated Kotlin, so nothing but identifiers, with a package.
fn qualified_class(package: &str, value: &str) -> Result<(), String> {
    let identifier = |s: &str| {
        let mut chars = s.chars();
        chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    let parts: Vec<&str> = value.split('.').collect();
    if parts.len() < 2 || !parts.iter().all(|p| identifier(p)) {
        return Err(format!(
            "{package}: reamNative.android.modules {value:?} is not package.Class"
        ));
    }
    Ok(())
}

fn native_of(name: &str, root: &Path, pkg: &Value) -> Result<Option<NativePackage>, String> {
    let Some(native) = pkg.get("reamNative") else {
        return Ok(None);
    };
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_string);
    let mut out = NativePackage {
        name: name.to_string(),
        version: pkg
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("0.0.0")
            .to_string(),
        ..NativePackage::default()
    };
    // React Native's TurboModules: gone with React Native (orbit story 07-04).
    let gone = native.get("specs").is_some()
        || native
            .get("android")
            .is_some_and(|a| a.get("cxxModules").is_some());
    if gone {
        return Err(format!(
            "{name}: reamNative.specs and reamNative.android.cxxModules were React Native's TurboModules, \
             which a ream app no longer runs: declare JSI functions (reamNative.android.jsi) \
             or Kotlin modules (reamNative.android.modules)"
        ));
    }
    for krate in native
        .get("rust")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let manifest = text(krate, "manifest")
            .ok_or_else(|| format!("{name}: reamNative.rust[].manifest is required"))?;
        let lib = text(krate, "lib")
            .ok_or_else(|| format!("{name}: reamNative.rust[].lib is required"))?;
        if !lib.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(format!(
                "{name}: reamNative.rust[].lib {lib:?} is not a library name"
            ));
        }
        out.rust
            .push((inside(root, &manifest, "rust[].manifest", name)?, lib));
    }
    if let Some(android) = native.get("android") {
        if let Some(java) = text(android, "java") {
            out.java = Some(inside(root, &java, "android.java", name)?);
        }
        if let Some(gradle) = text(android, "gradle") {
            let dir = inside(root, &gradle, "android.gradle", name)?;
            if gradle_project(name)
                .chars()
                .any(|c| !(c.is_ascii_alphanumeric() || "-_.:".contains(c)))
            {
                return Err(format!(
                    "{name}: its name cannot name a Gradle project (reamNative.android.gradle)"
                ));
            }
            out.gradle = Some(dir);
        }
        if let Some(modules) = android.get("modules") {
            let modules = modules.as_object().ok_or_else(|| {
                format!("{name}: reamNative.android.modules must map JS names to Kotlin classes")
            })?;
            for (module, class) in modules {
                let class = class.as_str().unwrap_or_default();
                if module.is_empty()
                    || !module
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    return Err(format!(
                        "{name}: reamNative.android.modules {module:?} is not a module name"
                    ));
                }
                qualified_class(name, class)?;
                out.modules.push((module.clone(), class.to_string()));
            }
        }
        if let Some(cmake) = android.get("cmake") {
            let file = text(cmake, "file")
                .ok_or_else(|| format!("{name}: reamNative.android.cmake.file is required"))?;
            let link = text(cmake, "link")
                .ok_or_else(|| format!("{name}: reamNative.android.cmake.link is required"))?;
            if !link.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err(format!(
                    "{name}: reamNative.android.cmake.link {link:?} is not a CMake function name"
                ));
            }
            out.cmake = Some((inside(root, &file, "android.cmake.file", name)?, link));
        }
        if let Some(provider) = text(android, "bundleProvider") {
            out.bundle_provider = Some(static_method(name, "bundleProvider", provider)?);
        }
        if let Some(initializer) = text(android, "initializer") {
            out.initializer = Some(static_method(name, "initializer", initializer)?);
        }
        for entry in android
            .get("jsi")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let header = text(entry, "header")
                .ok_or_else(|| format!("{name}: reamNative.android.jsi[].header is required"))?;
            let install = text(entry, "install")
                .ok_or_else(|| format!("{name}: reamNative.android.jsi[].install is required"))?;
            let identifier = |s: &str| {
                !s.is_empty()
                    && !s.starts_with(|c: char| c.is_ascii_digit())
                    && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            };
            let header_ok = header
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_./-".contains(c))
                && !header.contains("..")
                && !header.starts_with('/');
            let install_ok = install.split("::").all(identifier);
            if !header_ok || !install_ok {
                return Err(format!(
                    "{name}: reamNative.android.jsi[] {header:?} / {install:?} is not a header and a C++ function (ns::install)"
                ));
            }
            out.jsi.push(JsiInstall { header, install });
        }
    }
    Ok(Some(out))
}

/// Every installed dependency, direct or not, that declares native parts,
/// in a stable order (by name).
pub fn native_packages(root: &Path) -> Result<Vec<NativePackage>, String> {
    let app = package_json(root).ok_or("package.json not found or unreadable")?;
    let mut queue: VecDeque<(String, PathBuf)> = dependency_names(&app)
        .into_iter()
        .map(|n| (n, root.to_path_buf()))
        .collect();
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    while let Some((name, from)) = queue.pop_front() {
        let Some(dir) = find_package(&from, &name) else {
            continue;
        };
        let dir = dir.canonicalize().unwrap_or(dir);
        if !seen.insert(dir.clone()) {
            continue;
        }
        let Some(pkg) = package_json(&dir) else {
            continue;
        };
        if let Some(native) = native_of(&name, &dir, &pkg)? {
            found.push(native);
        }
        queue.extend(dependency_names(&pkg).into_iter().map(|n| (n, dir.clone())));
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

/// The native runtime an update must match: Hermes' version (its bytecode
/// format) and every native package's name and version. JS built against another set may call
/// native code this build lacks, so a phone refuses it and waits for a store
/// update (@c9up/robledo checks it; `android:publish` stamps it).
pub fn runtime_version(layout: &Layout, natives: &[NativePackage]) -> String {
    let mut parts = vec![format!("hermes@{}", layout.hermes_version())];
    let mut packages: Vec<String> = natives
        .iter()
        .map(|n| format!("{}@{}", n.name, n.version))
        .collect();
    packages.sort();
    parts.extend(packages);
    let digest = Sha256::digest(parts.join("\n").as_bytes());
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------- generation

const T_SETTINGS: &str = include_str!("mobile/android/settings.gradle");
const T_BUILD: &str = include_str!("mobile/android/build.gradle");
const T_PROPERTIES: &str = include_str!("mobile/android/gradle.properties");
const T_APP: &str = include_str!("mobile/android/app.gradle");
const T_MANIFEST: &str = include_str!("mobile/android/AndroidManifest.xml");
const T_ACTIVITY: &str = include_str!("mobile/android/MainActivity.kt");
const T_APPLICATION: &str = include_str!("mobile/android/MainApplication.kt");
const T_CMAKE: &str = include_str!("mobile/android/CMakeLists.txt");
const T_ORBIT_APP: &str = include_str!("mobile/android/orbit_app.cpp");
const T_STRINGS: &str = include_str!("mobile/android/strings.xml");
const T_STYLES: &str = include_str!("mobile/android/styles.xml");
const T_STYLES_NIGHT: &str = include_str!("mobile/android/styles-night.xml");
const T_BUNDLER: &str = include_str!("mobile/bundle.mjs");
const T_PROGUARD: &str = include_str!("mobile/android/proguard-rules.pro");
const T_GRADLEW: &str = include_str!("mobile/android/gradlew");
const T_GRADLEW_BAT: &str = include_str!("mobile/android/gradlew.bat");
const T_WRAPPER_PROPERTIES: &str = include_str!("mobile/android/gradle/gradle-wrapper.properties");
const B_WRAPPER_JAR: &[u8] = include_bytes!("mobile/android/gradle/gradle-wrapper.jar");
const B_DEBUG_KEYSTORE: &[u8] = include_bytes!("mobile/android/debug.keystore");
const B_ICON: &[u8] = include_bytes!("mobile/android/res/ic_launcher.png");
const B_ICON_ROUND: &[u8] = include_bytes!("mobile/android/res/ic_launcher_round.png");

/// `{{key}}` → value; a key left unfilled is a bug in this file.
fn fill(template: &str, values: &[(&str, String)]) -> String {
    let mut out = template.to_string();
    for (key, value) in values {
        out = out.replace(&format!("{{{{{key}}}}}"), value);
    }
    debug_assert!(!out.contains("{{"), "unfilled template key in:\n{out}");
    out
}

/// A path as Gradle and CMake take it: forward slashes, quotes escaped.
fn gradle_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .replace('"', "\\\"")
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "\\'")
}

/// Write a generated file under `.ream/`. A link or a non-regular file at
/// the destination is refused, as `generate:key` refuses one: `.ream/` sits in
/// the project, and a repository that commits a link there would otherwise
/// have every build write into the file it points to.
fn write(path: &Path, contents: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    // Rewritten only when it changed, so Gradle's up-to-date checks hold.
    if crate::commands::regular_file_or_absent(path)?
        && std::fs::read(path).ok().as_deref() == Some(contents)
    {
        return Ok(());
    }
    crate::commands::write_regular_file(path, contents, 0o666)
}

/// The directories `ream android:*` writes under the project, and the
/// tools it builds with.
pub struct Layout {
    pub root: PathBuf,
    pub ream: PathBuf,
    pub android: PathBuf,
    pub rust: PathBuf,
    /// @c9up/orbit's directory (its link followed): `hermes-compiler`, its
    /// dependency, is found from there, which an app under pnpm's isolated
    /// linker does not see from its own node_modules.
    pub orbit: PathBuf,
}

impl Layout {
    pub fn new(root: &Path) -> Result<Layout, String> {
        let root = root
            .canonicalize()
            .map_err(|e| format!("{}: {e}", root.display()))?;
        let orbit = find_package(&root, "@c9up/orbit")
            .ok_or("@c9up/orbit is not installed: a ream mobile app renders through it")?;
        let orbit = orbit.canonicalize().unwrap_or(orbit);
        let ream = root.join(".ream");
        Ok(Layout {
            android: ream.join("android"),
            rust: ream.join("rust"),
            ream,
            root,
            orbit,
        })
    }

    /// `hermes-compiler`, the Hermes release orbit's host is built against.
    fn hermes_compiler(&self) -> Option<PathBuf> {
        find_package(&self.orbit, "hermes-compiler")
    }

    /// Hermes' version: the compiler's, which the app's `hermes-android`
    /// must match (one bytecode format).
    pub fn hermes_version(&self) -> String {
        self.hermes_compiler()
            .and_then(|dir| package_json(&dir))
            .and_then(|p| p.get("version").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default()
    }

    /// What the build needs and the app does not have, as one message naming
    /// the install that fixes it — before anything is generated or compiled,
    /// rather than from deep inside Gradle.
    pub fn check_tooling(&self) -> Result<(), String> {
        let mut missing = Vec::new();
        if find_package(&self.root, "esbuild").is_none() {
            missing.push("The app's bundler is missing: pnpm add -D esbuild".to_string());
        }
        if self.hermes_compiler().is_none() {
            missing.push(
                "Hermes' compiler (hermes-compiler, a dependency of @c9up/orbit) is missing: reinstall the app's dependencies"
                    .to_string(),
            );
        }
        if missing.is_empty() {
            return Ok(());
        }
        Err(format!(
            "The Android build cannot start:\n  - {}",
            missing.join("\n  - ")
        ))
    }
}

/// Write `.ream/android` for `config` and the native packages.
/// The app's styles for the phone: Tailwind over the app, as its web build
/// runs it, compiled into the table orbit reads (`.ream/orbit-styles.json`,
/// which the bundler resolves `@c9up/orbit-styles` to). The entry is `mobile.css`, else
/// `@import "tailwindcss"` scanning the mobile entry's directory. Without
/// Tailwind installed the table is empty: every class is reported unknown.
fn styles(layout: &Layout, config: &MobileConfig) -> Result<Vec<Face>, String> {
    let out = layout.ream.join("orbit-styles.json");
    // The app's own Tailwind, from its node_modules.
    let bin = crate::tools::local_bin(&layout.root, "tailwindcss")
        .unwrap_or_else(|| layout.root.join("node_modules/.bin/tailwindcss"));
    if !bin.exists() {
        if config.css.is_some() {
            return Err("mobile.css is set but Tailwind is not installed: pnpm add -D tailwindcss @tailwindcss/cli".into());
        }
        crate::ui::warning(
            "Tailwind is not installed: classes will not style the app (pnpm add -D tailwindcss @tailwindcss/cli)",
        );
        let empty = serde_json::json!({ "version": 1, "properties": {}, "rules": [], "inert": [] });
        write(&out, empty.to_string().as_bytes())?;
        return Ok(Vec::new());
    }
    let input = match &config.css {
        Some(css) => layout.root.join(css),
        None => {
            let dir = config.entry.parent().unwrap_or(Path::new("."));
            let source = Path::new("..").join(dir);
            let entry = layout.ream.join("orbit-input.css");
            write(
                &entry,
                format!(
                    "/* Generated by `ream android:*`: Tailwind over the mobile app (set mobile.css to use your own). */\n@import \"tailwindcss\";\n@source \"{}\";\n",
                    source.display().to_string().replace('\\', "/")
                )
                .as_bytes(),
            )?;
            entry
        }
    };
    let compiled = layout.ream.join("orbit.css");
    crate::ui::info("Tailwind");
    let result = Command::new(&bin)
        .current_dir(&layout.root)
        .arg("-i")
        .arg(&input)
        .arg("-o")
        .arg(&compiled)
        .output()
        .map_err(|e| format!("Tailwind: {e}"))?;
    if !result.status.success() {
        return Err(format!(
            "Tailwind failed on {}:\n{}",
            input.display(),
            String::from_utf8_lossy(&result.stderr).trim()
        ));
    }
    let css =
        std::fs::read_to_string(&compiled).map_err(|e| format!("{}: {e}", compiled.display()))?;
    let mut table = crate::css::compile(&css);
    let faces = font_faces(&layout.root, config, &mut table);
    write(&out, table.to_string().as_bytes())?;
    Ok(faces)
}

/// An `@font-face` of the app's stylesheet whose file is in `mobile.assets`.
#[derive(Debug, PartialEq)]
struct Face {
    family: String,
    weight: (u32, u32),
    italic: bool,
    /// The file in the app.
    source: PathBuf,
    /// Its path in the APK's assets: the file itself, or its TrueType
    /// decoding under `FONTS_DIR` for a WOFF or WOFF2 file.
    asset: String,
}

/// The folder of the APK's assets ream-cli writes the app's fonts in: the
/// faces (`fonts.json`) and the WOFF and WOFF2 files decoded, which
/// Android's text stack cannot read.
const FONTS_DIR: &str = "orbit-fonts";

/// Find each `@font-face` of the table in `mobile.assets`. A `url()` is a
/// path of the web app (`/static/fonts/a.woff2`): the first file of the
/// folder it ends with is taken (`static/fonts/a.woff2`, `fonts/a.woff2`,
/// `a.woff2`). A face none of whose files is there is reported and left
/// out of the table, so its text falls back to the system font rather than
/// to nothing.
fn font_faces(root: &Path, config: &MobileConfig, table: &mut Value) -> Vec<Face> {
    let Some(fonts) = table.get_mut("fonts").and_then(Value::as_array_mut) else {
        return Vec::new();
    };
    let folder = config.assets.as_ref().map(|a| root.join(a));
    let mut faces = Vec::new();
    fonts.retain_mut(|font| {
        let family = font["family"].as_str().unwrap_or("").to_string();
        let urls: Vec<&str> = font["src"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let found = folder.as_ref().and_then(|folder| {
            urls.iter().find_map(|url| {
                let path = url.split(['?', '#']).next().unwrap_or("");
                if path.contains("://") || path.starts_with("data:") {
                    return None;
                }
                let parts: Vec<&str> = path
                    .split('/')
                    .filter(|p| !p.is_empty() && *p != "." && *p != "..")
                    .collect();
                (0..parts.len()).find_map(|i| {
                    let name = parts[i..].join("/");
                    folder.join(&name).is_file().then_some(name)
                })
            })
        });
        let Some(name) = found else {
            let names = urls.iter().map(|u| format!("url({u})")).collect::<Vec<_>>().join(", ");
            crate::ui::warning(&match &config.assets {
                Some(assets) => format!(
                    "@font-face \"{family}\": none of {names} is in mobile.assets ({}): its text falls back to the system font",
                    assets.display()
                ),
                None => format!(
                    "@font-face \"{family}\": set mobile.assets to a folder that holds {names}: its text falls back to the system font"
                ),
            });
            return false;
        };
        let lower = name.to_ascii_lowercase();
        let asset = if lower.ends_with(".woff2") || lower.ends_with(".woff") {
            format!("{FONTS_DIR}/{name}.ttf")
        } else {
            name.clone()
        };
        let weight = |i: usize| font["weight"][i].as_u64().unwrap_or(400) as u32;
        faces.push(Face {
            family,
            weight: (weight(0), weight(1)),
            italic: font["italic"].as_bool().unwrap_or(false),
            source: folder.as_ref().map(|f| f.join(&name)).unwrap_or_default(),
            asset: asset.clone(),
        });
        font["src"] = Value::String(asset);
        true
    });
    if fonts.is_empty() {
        if let Some(t) = table.as_object_mut() {
            t.remove("fonts");
        }
    }
    faces
}

/// Write the app's fonts in the APK's assets (`dir`): `FONTS_DIR/fonts.json`,
/// which orbit reads to build a typeface, and each WOFF or WOFF2 file
/// decoded into TrueType. What an earlier run left there is removed.
fn font_assets(dir: &Path, faces: &[Face]) -> Result<(), String> {
    let fonts = dir.join(FONTS_DIR);
    let mut keep: HashSet<PathBuf> = HashSet::new();
    if !faces.is_empty() {
        let list: Vec<Value> = faces
            .iter()
            .map(|f| {
                serde_json::json!({
                    "family": f.family,
                    "weight": [f.weight.0, f.weight.1],
                    "italic": f.italic,
                    "file": f.asset,
                })
            })
            .collect();
        write(
            &fonts.join("fonts.json"),
            Value::Array(list).to_string().as_bytes(),
        )?;
        keep.insert(PathBuf::from(FONTS_DIR).join("fonts.json"));
        for face in faces {
            let Some(relative) = face.asset.strip_prefix(&format!("{FONTS_DIR}/")) else {
                continue;
            };
            let target = fonts.join(relative);
            keep.insert(PathBuf::from(&face.asset));
            let raw = std::fs::read(&face.source)
                .map_err(|e| format!("{}: {e}", face.source.display()))?;
            let woff2 = raw.starts_with(b"wOF2");
            let decoded = if woff2 {
                wuff::decompress_woff2(&raw)
            } else {
                wuff::decompress_woff1(&raw)
            }
            .map_err(|e| {
                format!(
                    "{}: not a readable WOFF{} file ({e:?})",
                    face.source.display(),
                    if woff2 { "2" } else { "" }
                )
            })?;
            // Unchanged, the file is left alone: Gradle sees nothing new to package.
            if std::fs::read(&target).ok().as_deref() != Some(decoded.as_slice()) {
                write(&target, &decoded)?;
            }
        }
    }
    remove_stale_fonts(dir, &fonts, &keep)
}

fn remove_stale_fonts(base: &Path, dir: &Path, keep: &HashSet<PathBuf>) -> Result<(), String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            remove_stale_fonts(base, &path, keep)?;
            let _ = std::fs::remove_dir(&path);
        } else if !keep.contains(path.strip_prefix(base).unwrap_or(&path)) {
            std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    if dir == base.join(FONTS_DIR) && keep.is_empty() {
        let _ = std::fs::remove_dir(dir);
    }
    Ok(())
}

pub fn generate(
    layout: &Layout,
    config: &MobileConfig,
    natives: &[NativePackage],
    ndk_version: &str,
) -> Result<(), String> {
    if !natives.iter().any(|n| n.name == "@c9up/orbit") {
        return Err("@c9up/orbit is not installed: a ream mobile app renders through it".into());
    }
    let providers: Vec<(&str, &str)> = natives
        .iter()
        .filter_map(|n| n.bundle_provider.as_deref().map(|p| (n.name.as_str(), p)))
        .collect();
    if providers.len() > 1 {
        return Err(format!(
            "Several packages pick the JS bundle to launch ({}): keep one",
            providers
                .iter()
                .map(|(n, _)| *n)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if config.updates.is_some() && providers.is_empty() {
        return Err(
            "mobile.updates is set but no installed package applies updates: add @c9up/robledo"
                .into(),
        );
    }
    // Called in every build so the package can open its state; its choice
    // is used in release builds only (a debug build loads its JS from
    // `android:run`'s server).
    let (bundle_file, bundle_note) = providers
        .first()
        .map(|(name, provider)| {
            (
                format!("{provider}(this).takeUnless {{ BuildConfig.DEBUG }}"),
                format!(", or the update {name} picks"),
            )
        })
        .unwrap_or_else(|| ("null".to_string(), String::new()));
    // Each package's start hook, in the packages' order, before the JS starts.
    let initializers = natives
        .iter()
        .filter_map(|n| {
            n.initializer
                .as_deref()
                .map(|method| format!("    // {}\n    {method}(this)\n", n.name))
        })
        .collect::<String>();
    let a = &layout.android;
    let gradle_name: String = config
        .name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let id_dir = config.id.replace('.', "/");
    let release = config.signing.as_ref().map(|s| {
        (
            format!(
                "        release {{\n            storeFile file(\"{}\")\n            storePassword System.getenv(\"REAM_ANDROID_STORE_PASSWORD\")\n            keyAlias \"{}\"\n            keyPassword System.getenv(\"REAM_ANDROID_KEY_PASSWORD\")\n        }}\n",
                gradle_path(&layout.root.join(&s.keystore)),
                s.alias.replace('"', "\\\""),
            ),
            "            signingConfig signingConfigs.release\n".to_string(),
        )
    });
    // Every module name once: JS reaches a module by its name alone.
    let mut names = HashSet::new();
    for (package, module) in natives
        .iter()
        .flat_map(|n| n.modules.iter().map(move |(m, _)| (&n.name, m)))
    {
        if !names.insert(module) {
            return Err(format!(
                "Two packages register the native module {module:?} ({package} is one): keep one"
            ));
        }
    }
    let modules = natives
        .iter()
        .flat_map(|n| {
            n.modules.iter().map(move |(module, class)| {
                format!(
                    "    // {}\n    com.c9up.orbit.modules.OrbitModules.register(\"{module}\") {{ {class}(it) }}\n",
                    n.name
                )
            })
        })
        .collect::<String>();
    let libraries: Vec<(String, String)> = natives
        .iter()
        .filter_map(|n| {
            n.gradle
                .as_ref()
                .map(|dir| (gradle_project(&n.name), gradle_path(dir)))
        })
        .collect();
    let gradle_includes = libraries
        .iter()
        .map(|(project, dir)| {
            format!("include \"{project}\"\nproject(\"{project}\").projectDir = file(\"{dir}\")\n")
        })
        .collect::<String>();
    let gradle_deps = libraries
        .iter()
        .map(|(project, _)| format!("    implementation project(\"{project}\")\n"))
        .collect::<String>();
    let java_dirs = natives
        .iter()
        .filter_map(|n| n.java.as_ref())
        .map(|p| format!("\"{}\"", gradle_path(p)))
        .collect::<Vec<_>>()
        .join(", ");
    let jsi: Vec<(&str, &JsiInstall)> = natives
        .iter()
        .flat_map(|n| n.jsi.iter().map(move |j| (n.name.as_str(), j)))
        .collect();
    let values = [
        ("gradleName", gradle_name.clone()),
        ("minSdk", MIN_SDK.to_string()),
        ("ndkVersion", ndk_version.to_string()),
        (
            "abiFilters",
            config
                .abis
                .iter()
                .map(|abi| format!("\"{}\"", abi.replace('"', "")))
                .collect::<Vec<_>>()
                .join(", "),
        ),
        ("hermesVersion", layout.hermes_version()),
        ("version", config.version.replace('"', "")),
        ("id", config.id.clone()),
        ("build", config.build.to_string()),
        ("bundleFile", bundle_file),
        ("bundleNote", bundle_note),
        ("initializers", initializers),
        (
            "networkSecurity",
            if cleartext_update_host(config).is_some() {
                "\n      android:networkSecurityConfig=\"@xml/ream_network_security\"".to_string()
            } else {
                String::new()
            },
        ),
        ("javaDirs", java_dirs),
        ("gradleIncludes", gradle_includes),
        ("gradleDeps", gradle_deps),
        ("modules", modules),
        ("rustDir", gradle_path(&layout.rust)),
        (
            "releaseSigning",
            release.as_ref().map(|r| r.0.clone()).unwrap_or_default(),
        ),
        (
            "releaseSigningUse",
            release.map(|r| r.1).unwrap_or_default(),
        ),
        (
            "permissions",
            config
                .permissions
                .iter()
                .map(|p| {
                    format!(
                        "    <uses-permission android:name=\"{}\" />\n",
                        xml_escape(p)
                    )
                })
                .collect(),
        ),
        ("name", xml_escape(&config.name)),
        (
            "cmakeLinks",
            natives
                .iter()
                .filter_map(|n| n.cmake.as_ref().map(|c| (n, c)))
                .map(|(n, (file, link))| {
                    format!(
                        "# {}\ninclude(\"{}\")\n{link}(${{CMAKE_PROJECT_NAME}})\n",
                        n.name,
                        gradle_path(file)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        (
            "jsiIncludes",
            jsi.iter()
                .map(|(package, j)| format!("// {package}\n#include <{}>\n", j.header))
                .collect(),
        ),
        (
            "jsiInstalls",
            jsi.iter()
                .map(|(_, j)| format!("  {}(rt);\n", j.install))
                .collect(),
        ),
    ];
    let main = a.join("app/src/main");
    write(
        &a.join("settings.gradle"),
        fill(T_SETTINGS, &values).as_bytes(),
    )?;
    write(&a.join("build.gradle"), fill(T_BUILD, &values).as_bytes())?;
    write(
        &a.join("gradle.properties"),
        fill(T_PROPERTIES, &values).as_bytes(),
    )?;
    write(&a.join("gradlew"), T_GRADLEW.as_bytes())?;
    write(&a.join("gradlew.bat"), T_GRADLEW_BAT.as_bytes())?;
    write(
        &a.join("gradle/wrapper/gradle-wrapper.properties"),
        T_WRAPPER_PROPERTIES.as_bytes(),
    )?;
    write(&a.join("gradle/wrapper/gradle-wrapper.jar"), B_WRAPPER_JAR)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(a.join("gradlew"), std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("gradlew: {e}"))?;
    }
    write(&a.join("app/build.gradle"), fill(T_APP, &values).as_bytes())?;
    write(&a.join("app/proguard-rules.pro"), T_PROGUARD.as_bytes())?;
    write(&a.join("app/debug.keystore"), B_DEBUG_KEYSTORE)?;
    write(
        &main.join("AndroidManifest.xml"),
        fill(T_MANIFEST, &values).as_bytes(),
    )?;
    // An id changed since the last run leaves the old package's activity behind.
    let java = main.join("java");
    if java.exists() && !java.join(&id_dir).join("MainActivity.kt").exists() {
        std::fs::remove_dir_all(&java).map_err(|e| format!("{}: {e}", java.display()))?;
    }
    write(
        &main.join(format!("java/{id_dir}/MainActivity.kt")),
        fill(T_ACTIVITY, &values).as_bytes(),
    )?;
    write(
        &main.join(format!("java/{id_dir}/MainApplication.kt")),
        fill(T_APPLICATION, &values).as_bytes(),
    )?;
    write(
        &main.join("jni/CMakeLists.txt"),
        fill(T_CMAKE, &values).as_bytes(),
    )?;
    write(
        &main.join("jni/orbit_app.cpp"),
        fill(T_ORBIT_APP, &values).as_bytes(),
    )?;
    write(
        &main.join("res/values/strings.xml"),
        fill(T_STRINGS, &values).as_bytes(),
    )?;
    write(&main.join("res/values/styles.xml"), T_STYLES.as_bytes())?;
    write(
        &main.join("res/values-night/styles.xml"),
        T_STYLES_NIGHT.as_bytes(),
    )?;
    // One density: Android scales the icon for the others.
    let (icon, round) = match &config.icon {
        Some(path) => {
            let bytes = std::fs::read(layout.root.join(path))
                .map_err(|e| format!("{}: {e}", path.display()))?;
            (bytes.clone(), bytes)
        }
        None => (B_ICON.to_vec(), B_ICON_ROUND.to_vec()),
    };
    write(&main.join("res/mipmap-xxxhdpi/ic_launcher.png"), &icon)?;
    write(
        &main.join("res/mipmap-xxxhdpi/ic_launcher_round.png"),
        &round,
    )?;
    write(&layout.ream.join("bundle.mjs"), T_BUNDLER.as_bytes())?;
    let faces = styles(layout, config)?;
    // Android refuses plain http in a release build: an update server on
    // this computer (or the emulator's host) is let through, and only it.
    let security = main.join("res/xml/ream_network_security.xml");
    match cleartext_update_host(config) {
        Some(host) => {
            let xml = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!-- Generated by `ream android:*`: plain http to the local update server only. -->\n<network-security-config>\n  <domain-config cleartextTrafficPermitted=\"true\">\n    <domain includeSubdomains=\"false\">{}</domain>\n  </domain-config>\n</network-security-config>\n",
                xml_escape(&host)
            );
            write(&security, xml.as_bytes())?;
        }
        None => {
            let _ = std::fs::remove_file(&security);
        }
    }
    app_assets(&layout.root, config, &main.join("assets"))?;
    font_assets(&main.join("assets"), &faces)?;
    // What the update package reads at the app's start (see @c9up/robledo).
    let updates_config = main.join("assets/ream-updates.json");
    match &config.updates {
        Some(updates) => {
            let value = updates_config_json(
                config,
                updates,
                &runtime_version(layout, natives),
                now_seconds()?,
            );
            write(&updates_config, value.to_string().as_bytes())?;
        }
        None => {
            let _ = std::fs::remove_file(&updates_config);
        }
    }
    // What a build on React Native generated (before orbit story 07-04).
    for stale in [
        a.join("package.json"),
        a.join("specs"),
        main.join("jni/OnLoad.cpp"),
        main.join("res/drawable/rn_edit_text_material.xml"),
        layout.ream.join("metro.config.cjs"),
        layout.ream.join("react-native.config.js"),
        layout.ream.join("package.json"),
    ] {
        if stale.is_dir() {
            std::fs::remove_dir_all(&stale).map_err(|e| format!("{}: {e}", stale.display()))?;
        } else if stale.is_file() {
            std::fs::remove_file(&stale).map_err(|e| format!("{}: {e}", stale.display()))?;
        }
    }
    let ignore = layout.ream.join(".gitignore");
    if !ignore.exists() {
        write(&ignore, b"# Generated by ream: never committed.\n*\n")?;
    }
    Ok(())
}

// ---------------------------------------------------------------- NDK and Rust

/// `27.1.12297006` > `26.3.11579264`, part by part.
fn version_key(name: &str) -> Vec<u64> {
    name.split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

/// The NDK to build with: ANDROID_NDK_HOME / ANDROID_NDK_ROOT, else the
/// newest under the SDK's `ndk/` (ANDROID_HOME, ANDROID_SDK_ROOT, or the
/// default SDK location).
pub fn find_ndk(
    env: &dyn Fn(&str) -> Option<String>,
    home: Option<PathBuf>,
) -> Result<PathBuf, String> {
    for key in ["ANDROID_NDK_HOME", "ANDROID_NDK_ROOT"] {
        if let Some(dir) = env(key).filter(|d| !d.is_empty()) {
            let dir = PathBuf::from(dir);
            if dir.is_dir() {
                return Ok(dir);
            }
            return Err(format!(
                "{key} is {} but no such directory exists",
                dir.display()
            ));
        }
    }
    let mut sdks: Vec<PathBuf> = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .iter()
        .filter_map(|k| env(k).filter(|d| !d.is_empty()).map(PathBuf::from))
        .collect();
    if let Some(home) = home {
        sdks.push(home.join("Android/Sdk"));
        sdks.push(home.join("Library/Android/sdk"));
    }
    for sdk in sdks {
        let Ok(entries) = std::fs::read_dir(sdk.join("ndk")) else {
            continue;
        };
        let newest = entries
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().into_string().ok())
            .max_by_key(|name| version_key(name));
        if let Some(name) = newest {
            return Ok(sdk.join("ndk").join(name));
        }
    }
    Err("No Android NDK found: install one with the SDK manager (ndk;27.1.12297006), or set ANDROID_NDK_HOME".into())
}

fn ndk_version(ndk: &Path) -> String {
    let props = std::fs::read_to_string(ndk.join("source.properties")).unwrap_or_default();
    props
        .lines()
        .find_map(|l| {
            l.strip_prefix("Pkg.Revision")
                .map(|r| r.trim_start_matches([' ', '=']).trim().to_string())
        })
        .or_else(|| ndk.file_name().and_then(|n| n.to_str()).map(str::to_string))
        .unwrap_or_default()
}

pub fn rust_triple(abi: &str) -> &'static str {
    match abi {
        "arm64-v8a" => "aarch64-linux-android",
        "armeabi-v7a" => "armv7-linux-androideabi",
        "x86" => "i686-linux-android",
        _ => "x86_64-linux-android",
    }
}

/// The NDK clang prefix differs from the Rust triple for 32-bit ARM.
fn clang_triple(abi: &str) -> &'static str {
    match abi {
        "armeabi-v7a" => "armv7a-linux-androideabi",
        other => rust_triple(other),
    }
}

fn ndk_host() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin-x86_64"
    } else if cfg!(target_os = "windows") {
        "windows-x86_64"
    } else {
        "linux-x86_64"
    }
}

/// Cross-compile each native package's Rust crates for each ABI, into
/// `.ream/rust/<abi>/lib<name>.a`, which the generated CMake links.
pub fn build_rust(
    layout: &Layout,
    natives: &[NativePackage],
    abis: &[String],
    ndk: &Path,
) -> Result<(), String> {
    let crates: Vec<&(PathBuf, String)> = natives.iter().flat_map(|n| &n.rust).collect();
    if crates.is_empty() {
        return Ok(());
    }
    let installed = Command::new("rustup")
        .args(["target", "list", "--installed"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string());
    let bin = ndk
        .join("toolchains/llvm/prebuilt")
        .join(ndk_host())
        .join("bin");
    let ext = if cfg!(target_os = "windows") {
        ".cmd"
    } else {
        ""
    };
    for abi in abis {
        let triple = rust_triple(abi);
        if let Some(list) = &installed {
            if !list.lines().any(|l| l.trim() == triple) {
                return Err(format!(
                    "The Rust target {triple} is not installed: rustup target add {triple}"
                ));
            }
        }
        let env_triple = triple.to_uppercase().replace('-', "_");
        let linker = bin.join(format!("{}{MIN_SDK}-clang{ext}", clang_triple(abi)));
        let ar = bin.join(format!(
            "llvm-ar{}",
            if cfg!(target_os = "windows") {
                ".exe"
            } else {
                ""
            }
        ));
        for (manifest, lib) in &crates {
            crate::ui::info(&format!("Rust {lib} for {abi}"));
            let status = Command::new("cargo")
                .args(["build", "--release", "--target", triple, "--manifest-path"])
                .arg(manifest)
                .env("CARGO_TARGET_DIR", layout.rust.join("target"))
                .env(format!("CARGO_TARGET_{env_triple}_LINKER"), &linker)
                .env(format!("CC_{}", triple.replace('-', "_")), &linker)
                .env(format!("AR_{}", triple.replace('-', "_")), &ar)
                .status()
                .map_err(|e| format!("cargo: {e}"))?;
            if !status.success() {
                return Err(format!("Building {} for {abi} failed", manifest.display()));
            }
            let built = layout
                .rust
                .join("target")
                .join(triple)
                .join("release")
                .join(format!("lib{lib}.a"));
            let dest = layout.rust.join(abi).join(format!("lib{lib}.a"));
            std::fs::create_dir_all(dest.parent().unwrap_or(&layout.rust))
                .map_err(|e| e.to_string())?;
            std::fs::copy(&built, &dest).map_err(|e| format!("{}: {e}", built.display()))?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- build, install, run

pub struct BuildOptions {
    pub release: bool,
    pub bundle: bool,
}

/// Everything up to the APK (or AAB): config, generation, Rust, Gradle.
pub fn build(
    root: &Path,
    options: &BuildOptions,
) -> Result<(PathBuf, MobileConfig, Layout), String> {
    let config = read_config(root)?;
    if options.release && config.signing.is_none() {
        return Err(
            "A release build is signed with the app's keystore: set mobile.android.signing { keystore, alias } in reamrc.ts \
             (keytool -genkeypair -v -keystore release.keystore -alias release -keyalg RSA -keysize 2048 -validity 10000), \
             and REAM_ANDROID_STORE_PASSWORD / REAM_ANDROID_KEY_PASSWORD in the environment"
                .into(),
        );
    }
    if options.release {
        for key in ["REAM_ANDROID_STORE_PASSWORD", "REAM_ANDROID_KEY_PASSWORD"] {
            if std::env::var(key).map_or(true, |v| v.is_empty()) {
                return Err(format!(
                    "{key} is not set: the release keystore's passwords come from the environment"
                ));
            }
        }
    }
    let layout = Layout::new(root)?;
    layout.check_tooling()?;
    let natives = native_packages(&layout.root)?;
    let ndk = find_ndk(
        &|k| std::env::var(k).ok(),
        std::env::var_os("HOME").map(PathBuf::from),
    )?;
    crate::ui::info("Generating .ream/android");
    generate(&layout, &config, &natives, &ndk_version(&ndk))?;
    // The app's JS, as Hermes bytecode in the APK: what a release build runs,
    // and a debug build when `android:run`'s server does not answer.
    let js = layout.ream.join("bundle/index.bundle");
    bundle_js(&layout, &config, &js, !options.release)?;
    compile_bytecode(
        &layout,
        &js,
        &layout.android.join("app/src/main/assets/orbit.hbc"),
    )?;
    build_rust(&layout, &natives, &config.abis, &ndk)?;
    let task = match (options.bundle, options.release) {
        (true, _) => "bundleRelease",
        (false, true) => "assembleRelease",
        (false, false) => "assembleDebug",
    };
    crate::ui::info(&format!("Gradle {task}"));
    let gradlew = if cfg!(target_os = "windows") {
        "gradlew.bat"
    } else {
        "./gradlew"
    };
    let status = Command::new(layout.android.join(gradlew.trim_start_matches("./")))
        .current_dir(&layout.android)
        .arg(task)
        .env("ANDROID_NDK_HOME", &ndk)
        .status()
        .map_err(|e| format!("gradlew: {e}"))?;
    if !status.success() {
        return Err(format!("Gradle {task} failed"));
    }
    let outputs = layout.android.join("app/build/outputs");
    let artifact = match (options.bundle, options.release) {
        (true, _) => outputs.join("bundle/release/app-release.aab"),
        (false, true) => outputs.join("apk/release/app-release.apk"),
        (false, false) => outputs.join("apk/debug/app-debug.apk"),
    };
    if !artifact.is_file() {
        return Err(format!(
            "Gradle succeeded but {} is missing",
            artifact.display()
        ));
    }
    Ok((artifact, config, layout))
}

pub fn run_build(release: bool, bundle: bool) -> Result<(), String> {
    let root = std::env::current_dir().map_err(|e| e.to_string())?;
    let (artifact, _, _) = build(&root, &BuildOptions { release, bundle })?;
    crate::ui::success(&format!("Built {}", artifact.display()));
    Ok(())
}

fn adb() -> Command {
    let sdk_adb = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .map(|sdk| PathBuf::from(sdk).join("platform-tools/adb"))
        .find(|p| p.is_file());
    Command::new(sdk_adb.unwrap_or_else(|| PathBuf::from("adb")))
}

/// The device to install on: the one named, or the only one attached.
fn device(requested: Option<&str>) -> Result<String, String> {
    let output = adb()
        .arg("devices")
        .output()
        .map_err(|e| format!("adb: {e}"))?;
    let listed = String::from_utf8_lossy(&output.stdout);
    let devices: Vec<&str> = listed
        .lines()
        .skip(1)
        .filter_map(|l| l.split_once('\t'))
        .filter(|(_, state)| *state == "device")
        .map(|(serial, _)| serial)
        .collect();
    match requested {
        Some(serial) if devices.contains(&serial) => Ok(serial.to_string()),
        Some(serial) => Err(format!(
            "Device {serial} is not attached (adb devices: {})",
            devices.join(", ")
        )),
        None => match devices.as_slice() {
            [one] => Ok((*one).to_string()),
            [] => Err("No Android device or emulator attached (adb devices is empty)".into()),
            many => Err(format!(
                "Several devices attached ({}): pick one with --device",
                many.join(", ")
            )),
        },
    }
}

/// What adb's refusal means, and what to do about it.
fn install_failure(said: &str) -> String {
    let hint = if said.contains("INSTALL_FAILED_USER_RESTRICTED") {
        "the phone refused an install over USB: accept the prompt on its screen, or turn on \
         Developer options > Install via USB (MIUI and some others ask for each new app)"
    } else if said.contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE") {
        "an app with this id is installed with another signing key: uninstall it first \
         (adb uninstall <id>), or sign with the same key"
    } else if said.contains("INSTALL_FAILED_INSUFFICIENT_STORAGE") {
        "the device is out of storage"
    } else {
        "see adb's message above"
    };
    format!("adb install failed: {hint}\n{}", said.trim())
}

/// What `adb shell am start` said when it did not start the activity, or
/// None when it did. `am` reports a refused start (no such activity, an
/// intent nothing resolves, a permission denial) with a zero exit status on
/// some Android versions; adb itself exits nonzero when the device is gone.
/// `am`'s diagnostics name themselves before a line's first colon: `Error:`,
/// `Error type 3`, `Remote exception:`, `Exception occurred while executing`,
/// or a stack trace headed by its class (`java.lang.SecurityException:`).
/// Only that head is read: the `Starting: Intent { cmp=... }` line carries
/// the app id, which may contain "exception".
/// `bundle.mjs` (`startFailure`) applies the same rule to the debug build's
/// launches.
fn start_failure(succeeded: bool, said: &str) -> Option<String> {
    let refused = said.lines().any(|line| {
        let head = line.split(':').next().unwrap_or_default().trim();
        head.starts_with("Error") || head.to_ascii_lowercase().contains("exception")
    });
    if succeeded && !refused {
        return None;
    }
    let said = said.trim();
    Some(if said.is_empty() {
        "adb gave no message".to_string()
    } else {
        said.to_string()
    })
}

pub fn run_on_device(release: bool, requested: Option<&str>) -> Result<(), String> {
    let root = std::env::current_dir().map_err(|e| e.to_string())?;
    let serial = device(requested)?;
    let (apk, config, layout) = build(
        &root,
        &BuildOptions {
            release,
            bundle: false,
        },
    )?;
    crate::ui::info(&format!("Installing on {serial}"));
    let output = adb()
        .args(["-s", &serial, "install", "-r"])
        .arg(&apk)
        .output()
        .map_err(|e| format!("adb: {e}"))?;
    if !output.status.success() {
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return Err(install_failure(&said));
    }
    let activity = format!("{}/.MainActivity", config.id);
    if release {
        let output = adb()
            .args(["-s", &serial, "shell", "am", "start", "-n", &activity])
            .output()
            .map_err(|e| format!("adb: {e}"))?;
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if let Some(why) = start_failure(output.status.success(), &said) {
            return Err(format!("{} did not start on {serial}:\n{why}", config.name));
        }
        crate::ui::success(&format!("{} is running on {serial}", config.name));
        return Ok(());
    }
    // The debug build asks the phone's port 8081 for its JS: the server takes
    // 8081 when it is free, else the next free port, and adb maps 8081 to it.
    let port = dev_port();
    // adb prints the port it maps, a bare "8081" kept out of ream's lines.
    let reversed = adb()
        .args(["-s", &serial, "reverse", "tcp:8081"])
        .arg(format!("tcp:{port}"))
        .output()
        .map_err(|e| format!("adb: {e}"))?;
    if !reversed.status.success() {
        return Err(format!(
            "adb reverse failed: the debug build could not reach its JS on this computer\n{}",
            String::from_utf8_lossy(&reversed.stderr).trim()
        ));
    }
    if port != DEV_PORT {
        crate::ui::info(&format!(
            "Port {DEV_PORT} is taken: the JS is served on {port} (the phone still asks 8081)"
        ));
    }
    if let Some(debug) = forward_debugger(&serial, &config.id) {
        crate::ui::info(&format!(
            "Debugger: chrome://inspect (localhost:{debug}), or \
             devtools://devtools/bundled/js_app.html?experiments=true&v8only=true&ws=localhost:{debug}/orbit"
        ));
    }
    let adb_path = adb().get_program().to_os_string();
    let options = serde_json::json!({
        "mode": "serve",
        "root": layout.root,
        "entry": gradle_path(&config.entry),
        "styles": layout.ream.join("orbit-styles.json"),
        "out": layout.ream.join("dev/index.bundle"),
        "dev": true,
        "port": port,
        "adb": adb_path.to_string_lossy(),
        "serial": serial,
        "id": config.id,
        "activity": activity,
    });
    let mut server = Command::new("node")
        .current_dir(&layout.root)
        .arg(layout.ream.join("bundle.mjs"))
        .arg(options.to_string())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("node: {e}"))?;
    let stdout = server.stdout.take().ok_or("node: no output")?;
    use std::io::BufRead;
    for line in std::io::BufReader::new(stdout).lines() {
        let line = line.map_err(|e| format!("node: {e}"))?;
        match line.as_str() {
            "ream:ready" => crate::ui::success(&format!(
                "{} is running on {serial}: a saved change reloads it (Ctrl+C stops)",
                config.name
            )),
            "ream:rebuilt" => crate::ui::info("Reloaded"),
            "ream:failed" => {
                crate::ui::warning("The JS did not build: the app keeps the last bundle")
            }
            "ream:unlaunched" => crate::ui::warning(&format!(
                "{} did not start on {serial} (adb's message above): a saved change tries again",
                config.name
            )),
            _ => println!("{line}"),
        }
    }
    let status = server.wait().map_err(|e| format!("node: {e}"))?;
    if !status.success() {
        return Err("The JS server stopped with an error".into());
    }
    Ok(())
}

/// The port the phone asks for its JS.
const DEV_PORT: u16 = 8081;

/// A free port for the JS server: 8081 when nothing listens on it, else the
/// next free one (another app's server may hold 8081).
fn dev_port() -> u16 {
    free_port(DEV_PORT)
}

/// `first` when nothing listens on it, else the next free port.
fn free_port(first: u16) -> u16 {
    (first..first + 100)
        .find(|port| std::net::TcpListener::bind(("127.0.0.1", *port)).is_ok())
        .unwrap_or(first)
}

/// The port DevTools finds a debug build's debugger on, as Node's inspector.
const DEBUG_PORT: u16 = 9229;

/// The debug build's socket for the Hermes debugger (orbit's host serves the
/// Chrome DevTools protocol on it), forwarded to a port of this computer: the
/// port an earlier run forwarded to it, else 9229 or the next free one.
fn forward_debugger(serial: &str, id: &str) -> Option<u16> {
    let socket = debugger_socket(id);
    let listed = adb()
        .args(["-s", serial, "forward", "--list"])
        .output()
        .ok()?;
    if let Some(port) = forwarded_port(&String::from_utf8_lossy(&listed.stdout), serial, &socket) {
        return Some(port);
    }
    let port = free_port(DEBUG_PORT);
    let status = adb()
        .args(["-s", serial, "forward"])
        .arg(format!("tcp:{port}"))
        .arg(&socket)
        .stdout(std::process::Stdio::null())
        .status()
        .ok()?;
    status.success().then_some(port)
}

/// The abstract socket the debug build of app `id` serves DevTools on.
fn debugger_socket(id: &str) -> String {
    format!("localabstract:{id}.devtools")
}

/// In `adb forward --list` (`<serial> tcp:<port> <remote>` lines), the port
/// already forwarded to `socket` on `serial`.
fn forwarded_port(list: &str, serial: &str, socket: &str) -> Option<u16> {
    list.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let (device, local, remote) = (parts.next()?, parts.next()?, parts.next()?);
        if device != serial || remote != socket {
            return None;
        }
        local.strip_prefix("tcp:")?.parse().ok()
    })
}

/// The app's JS in one file (`out`, with `out.map`), by the app's esbuild
/// through `.ream/bundle.mjs`, which `generate` writes.
fn bundle_js(layout: &Layout, config: &MobileConfig, out: &Path, dev: bool) -> Result<(), String> {
    crate::ui::info("Bundling the app's JS");
    let options = serde_json::json!({
        "mode": "build",
        "root": layout.root,
        "entry": gradle_path(&config.entry),
        "styles": layout.ream.join("orbit-styles.json"),
        "out": out,
        "dev": dev,
    });
    let status = Command::new("node")
        .current_dir(&layout.root)
        .arg(layout.ream.join("bundle.mjs"))
        .arg(options.to_string())
        .status()
        .map_err(|e| format!("node: {e}"))?;
    if !status.success() {
        return Err("Bundling the JS failed (esbuild's errors above)".into());
    }
    Ok(())
}

/// `js` as Hermes bytecode at `out`.
fn compile_bytecode(layout: &Layout, js: &Path, out: &Path) -> Result<(), String> {
    crate::ui::info("Compiling it for Hermes");
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    // -Wno-undefined-variable: setTimeout, URL, fetch and the other web APIs
    // are globals orbit's host installs when it starts, which hermesc cannot
    // see; it warned about each of them.
    let status = Command::new(hermesc(layout)?)
        .args([
            "-O",
            "-Xes6-block-scoping",
            "-Wno-undefined-variable",
            "-emit-binary",
            "-out",
        ])
        .arg(out)
        .arg(js)
        .status()
        .map_err(|e| format!("hermesc: {e}"))?;
    if !status.success() {
        return Err("Hermes could not compile the bundle".into());
    }
    Ok(())
}

// ---------------------------------------------------------------- over-the-air updates

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Now, in whole seconds since the Unix epoch: what orders updates on the
/// phone. robledo refuses a `createdAt` of 0, so a clock before 1970 is an
/// error, never a zero stamp.
fn now_seconds() -> Result<u64, String> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
        .filter(|&t| t > 0)
        .ok_or_else(|| "The system clock is set before 1970: fix it before building".to_string())
}

/// `assets/ream-updates.json`, what robledo reads at the app's start:
/// - `embeddedCreatedAt`, when this build ran (seconds): the bundle inside the
///   app is at least that recent, so an update published before it is
///   refused, and dropped at launch once a store release brings this build;
/// - `appId`, the Android `applicationId`: an update must name the same app,
///   so one signed for another app with the same key is refused.
fn updates_config_json(
    config: &MobileConfig,
    updates: &Updates,
    runtime: &str,
    built_at: u64,
) -> Value {
    serde_json::json!({
        "url": updates.url,
        "publicKey": updates.public_key,
        "runtimeVersion": runtime,
        "platform": "android",
        "embeddedCreatedAt": built_at,
        "appId": config.id,
    })
}

/// The manifest `android:publish` signs: its exact bytes are what the phone
/// verifies. `createdAt` orders it after every update and build before it;
/// `appId` ties it to the app whose `applicationId` it names.
fn update_manifest(
    id: &str,
    created_at: u64,
    app_id: &str,
    runtime: &str,
    files: Vec<Value>,
) -> String {
    serde_json::json!({
        "id": id,
        "createdAt": created_at,
        "appId": app_id,
        "runtimeVersion": runtime,
        "platform": "android",
        "launch": "index.android.bundle",
        "files": files,
    })
    .to_string()
}

/// The 32-byte Ed25519 seed `android:publish` signs with: REAM_UPDATES_KEY
/// (base64), else the key file.
fn signing_key(key_file: &Path) -> Result<ed25519_dalek::SigningKey, String> {
    let text = match std::env::var("REAM_UPDATES_KEY") {
        Ok(value) if !value.trim().is_empty() => value,
        _ => std::fs::read_to_string(key_file).map_err(|e| {
            format!(
                "No update key: set REAM_UPDATES_KEY, or keep the key in {} (ream generate:update-key): {e}",
                key_file.display()
            )
        })?,
    };
    let seed: [u8; 32] = base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or("The update key is not a base64 32-byte Ed25519 seed")?;
    Ok(ed25519_dalek::SigningKey::from_bytes(&seed))
}

/// `ream generate:update-key`: a new key pair for signing updates.
///
/// The destination is checked the way `generate:key` checks `.env`: a
/// repository that commits `robledo.key` as a link would otherwise carry the
/// private key wherever the link points (into `public/`, say), so a link or a
/// non-regular file is refused by name and nothing is written.
pub fn run_generate_update_key(out: Option<&str>, force: bool) -> Result<(), String> {
    let path = PathBuf::from(out.unwrap_or("robledo.key"));
    let present = crate::commands::regular_file_or_absent(&path)?;
    if present && !force {
        return Err(format!(
            "{} exists: a new key would make every installed app refuse the next update. --force replaces it",
            path.display()
        ));
    }
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| format!("No randomness from the system: {e}"))?;
    let key = ed25519_dalek::SigningKey::from_bytes(&seed);
    let encoded = base64::engine::general_purpose::STANDARD.encode(seed);
    // 0600 whether the file is created or replaced: `--force` over a file
    // readable by others restricts it before the key is written.
    crate::commands::write_owner_only_file(&path, format!("{encoded}\n").as_bytes())?;
    let public = base64::engine::general_purpose::STANDARD.encode(key.verifying_key().to_bytes());
    let readable = if cfg!(unix) {
        " (readable by you only)"
    } else {
        ""
    };
    crate::ui::success(&format!(
        "Wrote the update signing key to {}{readable}",
        path.display()
    ));
    println!("\n  mobile.updates.publicKey: '{public}'\n");
    crate::ui::info(
        "Put the public key in reamrc.ts. Keep the private key out of git (a project made by `ream new` already ignores robledo.key); on CI, pass it as REAM_UPDATES_KEY.",
    );
    Ok(())
}

fn hermesc(layout: &Layout) -> Result<PathBuf, String> {
    let os = if cfg!(target_os = "macos") {
        "osx-bin"
    } else if cfg!(target_os = "windows") {
        "win64-bin"
    } else {
        "linux64-bin"
    };
    let name = if cfg!(target_os = "windows") {
        "hermesc.exe"
    } else {
        "hermesc"
    };
    let path = layout
        .hermes_compiler()
        .unwrap_or_default()
        .join("hermesc")
        .join(os)
        .join(name);
    if path.is_file() {
        Ok(path)
    } else {
        Err(format!(
            "Hermes' compiler is missing ({}): reinstall the app's dependencies",
            path.display()
        ))
    }
}

/// Every file under `dir`, as relative forward-slash paths, sorted.
fn files_under(dir: &Path) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&at) else {
            continue;
        };
        for entry in entries {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(relative) = path.strip_prefix(dir) {
                out.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    out.sort();
    Ok(out)
}

/// `ream android:publish`: bundle the app's JS for its current native
/// runtime, sign it, and write it where the app's ream server (robledo)
/// serves it from. Installed apps of that runtime take it at their next start.
pub fn run_publish(key_file: Option<&str>) -> Result<(), String> {
    let root = std::env::current_dir().map_err(|e| e.to_string())?;
    let config = read_config(&root)?;
    let updates = config
        .updates
        .as_ref()
        .ok_or("mobile.updates is not set in reamrc.ts: there is nowhere to publish to")?;
    let key = signing_key(&root.join(key_file.unwrap_or("robledo.key")))?;
    let public = base64::engine::general_purpose::STANDARD.encode(key.verifying_key().to_bytes());
    if public != updates.public_key {
        return Err(
            "This key does not match mobile.updates.publicKey: installed apps would refuse what it signs".into(),
        );
    }
    let layout = Layout::new(&root)?;
    let natives = native_packages(&layout.root)?;
    let runtime = runtime_version(&layout, &natives);
    layout.check_tooling()?;
    write(&layout.ream.join("bundle.mjs"), T_BUNDLER.as_bytes())?;
    styles(&layout, &config)?;
    let work = layout.ream.join("publish");
    if work.exists() {
        std::fs::remove_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    }
    let files_dir = work.join("files");
    std::fs::create_dir_all(&files_dir).map_err(|e| e.to_string())?;
    let js = work.join("index.android.bundle.js");
    bundle_js(&layout, &config, &js, false)?;
    compile_bytecode(&layout, &js, &files_dir.join("index.android.bundle"))?;
    let mut entries = Vec::new();
    let mut bundle_digest = String::new();
    for path in files_under(&files_dir)? {
        let bytes = std::fs::read(files_dir.join(&path)).map_err(|e| format!("{path}: {e}"))?;
        let digest = hex(&Sha256::digest(&bytes));
        if path == "index.android.bundle" {
            bundle_digest = digest.clone();
        }
        entries.push(serde_json::json!({ "path": path, "sha256": digest, "size": bytes.len() }));
    }
    let created = now_seconds()?;
    let id = format!("{created}-{}", bundle_digest.get(..8).unwrap_or("0"));
    let manifest = update_manifest(&id, created, &config.id, &runtime, entries);
    use ed25519_dalek::Signer;
    let signature =
        base64::engine::general_purpose::STANDARD.encode(key.sign(manifest.as_bytes()).to_bytes());
    let runtime_dir = layout
        .root
        .join(&updates.directory)
        .join("android")
        .join(&runtime);
    let dest = runtime_dir.join(&id);
    std::fs::create_dir_all(&runtime_dir).map_err(|e| format!("{}: {e}", runtime_dir.display()))?;
    std::fs::rename(&files_dir, dest.join("files"))
        .or_else(|_| {
            std::fs::create_dir_all(&dest)?;
            std::fs::rename(&files_dir, dest.join("files"))
        })
        .map_err(|e| format!("{}: {e}", dest.display()))?;
    write(&dest.join("manifest.json"), manifest.as_bytes())?;
    write(
        &dest.join("manifest.sig"),
        format!("{signature}\n").as_bytes(),
    )?;
    // Last: the server starts answering it only once everything is there.
    let latest_tmp = runtime_dir.join("latest.tmp");
    write(&latest_tmp, format!("{id}\n").as_bytes())?;
    std::fs::rename(&latest_tmp, runtime_dir.join("latest")).map_err(|e| format!("latest: {e}"))?;
    crate::ui::success(&format!(
        "Published update {id} for runtime {runtime} ({} files) into {}",
        files_under(&dest.join("files"))?.len(),
        dest.display()
    ));
    crate::ui::info(
        "Deploy that directory with the app: phones of this runtime take it at their next start.",
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    /// What `ream generate:update-key` and `android:publish` write and sign
    /// with, fixed: a crypto crate upgrade that changed any of it would make
    /// every installed app refuse the next update. Values from ed25519-dalek 2,
    /// sha2 0.10 and base64 0.22; the same vectors are in robledo-client.
    #[test]
    fn keeps_the_update_keys_signatures_and_digests_of_earlier_releases() {
        use base64::Engine;
        use ed25519_dalek::Signer;
        let message = b"robledo update manifest vector";
        let seed = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
        let decoded: [u8; 32] = base64::engine::general_purpose::STANDARD
            .decode(&seed)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .expect("a 32-byte seed");
        let key = ed25519_dalek::SigningKey::from_bytes(&decoded);
        assert_eq!(
            base64::engine::general_purpose::STANDARD.encode(key.verifying_key().to_bytes()),
            "6kpsY+KcUgq+9VB7Ey7F+ZVHdq6+vnuSQh7qaRRG0iw="
        );
        assert_eq!(
            base64::engine::general_purpose::STANDARD.encode(key.sign(message).to_bytes()),
            "bkEEfchf5aF/atZ+tO0U5Tb254nZNLunaeSIx5YjjzJ3iLVS7RNsDPHUsBb9acM/nIFn3H81Uc12xZl2V3MzDg=="
        );
        assert_eq!(
            hex(&Sha256::digest(message)),
            "bb558155f17e9a932b286dd54c5d5e143ff8ab009824b1a2dfdb019895e4c961"
        );
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn a_package_s_start_hook_runs_before_the_js_starts() {
        let root = project("initializer");
        install(
            &root,
            "pkg",
            json!({ "reamNative": { "android": { "initializer": "com.example.Pkg.init" } } }),
        );
        let pkg = root.join("node_modules/pkg");
        let native = native_of("pkg", &pkg, &package_json(&pkg).unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(native.initializer.as_deref(), Some("com.example.Pkg.init"));
        // Written into Kotlin: nothing but identifiers.
        install(
            &root,
            "bad",
            json!({ "reamNative": { "android": { "initializer": "x.y.z(); evil" } } }),
        );
        let bad = root.join("node_modules/bad");
        assert!(native_of("bad", &bad, &package_json(&bad).unwrap())
            .unwrap_err()
            .contains("is not package.Class.method"));
    }

    // A symlink, as pnpm makes it: Unix here (Windows CI compiles the tests).
    #[cfg(unix)]
    #[test]
    fn finds_hermes_beside_orbit_behind_pnpm_s_link_and_names_what_is_missing() {
        let root = project("tooling");
        // pnpm's isolated linker: orbit and its own dependencies in the store,
        // only a link to orbit in the app's node_modules.
        let store = root.join("node_modules/.pnpm/@c9up+orbit@0.1.4/node_modules");
        for (name, version) in [
            ("@c9up/orbit", "0.1.4"),
            ("hermes-compiler", "250829098.0.17"),
        ] {
            std::fs::create_dir_all(store.join(name)).unwrap();
            std::fs::write(
                store.join(name).join("package.json"),
                json!({ "version": version }).to_string(),
            )
            .unwrap();
        }
        std::fs::create_dir_all(root.join("node_modules/@c9up")).unwrap();
        std::os::unix::fs::symlink(
            store.join("@c9up/orbit"),
            root.join("node_modules/@c9up/orbit"),
        )
        .unwrap();
        let layout = Layout::new(&root).unwrap();
        assert_eq!(
            layout.orbit,
            store.join("@c9up/orbit").canonicalize().unwrap()
        );
        // The Maven Hermes the app links is the compiler's release.
        assert_eq!(layout.hermes_version(), "250829098.0.17");
        // The app's bundler is still missing: named at once, with the install.
        let error = layout.check_tooling().unwrap_err();
        assert!(error.contains("pnpm add -D esbuild"), "{error}");
        assert!(!error.contains("hermes-compiler"), "{error}");
        install(&root, "esbuild", json!({}));
        Layout::new(&root).unwrap().check_tooling().unwrap();
        // Without orbit, nothing renders.
        let bare = project("tooling-bare");
        assert!(Layout::new(&bare).err().unwrap().contains("@c9up/orbit"));
    }

    #[test]
    fn the_js_server_takes_the_next_free_port_when_8081_is_held() {
        let port = dev_port();
        let held = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        assert_ne!(dev_port(), port);
        drop(held);
    }

    #[test]
    fn the_debugger_reuses_the_port_an_earlier_run_forwarded() {
        let socket = debugger_socket("com.example.app");
        assert_eq!(socket, "localabstract:com.example.app.devtools");
        let list = "other tcp:9229 localabstract:com.example.app.devtools\n\
                    abc tcp:8081 tcp:8081\n\
                    abc tcp:9230 localabstract:com.example.app.devtools\n";
        assert_eq!(forwarded_port(list, "abc", &socket), Some(9230));
        assert_eq!(
            forwarded_port(list, "abc", "localabstract:other.devtools"),
            None
        );
        assert_eq!(forwarded_port("", "abc", &socket), None);
    }

    /// The layout of an app at `root`, orbit installed in its node_modules.
    fn layout_at(root: &Path) -> Layout {
        Layout {
            root: root.to_path_buf(),
            ream: root.join(".ream"),
            android: root.join(".ream/android"),
            rust: root.join(".ream/rust"),
            orbit: root.join("node_modules/@c9up/orbit"),
        }
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ream-mobile-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn project(name: &str) -> PathBuf {
        let root = temp(name);
        std::fs::create_dir_all(root.join("mobile")).unwrap();
        std::fs::write(root.join("mobile/index.ts"), "").unwrap();
        root
    }

    #[test]
    fn reads_a_mobile_config_with_its_defaults() {
        let root = project("config");
        let config = parse_config(
            &json!({ "mobile": { "name": "Tessel", "id": "ch.c9up.tessel", "entry": "mobile/index.ts",
                                  "android": { "permissions": ["CAMERA", "com.example.CUSTOM"] } } }),
            &root,
        )
        .unwrap();
        assert_eq!(config.version, "1.0.0");
        assert_eq!(config.build, 1);
        assert_eq!(config.abis, vec!["arm64-v8a", "x86_64"]);
        assert_eq!(
            config.permissions,
            vec!["android.permission.CAMERA", "com.example.CUSTOM"]
        );
        assert_eq!(config.signing, None);
    }

    #[test]
    fn refuses_what_android_would() {
        let root = project("refuse");
        let base = |mobile: Value| parse_config(&json!({ "mobile": mobile }), &root).unwrap_err();
        assert!(
            base(json!({ "name": "A", "id": "tessel", "entry": "mobile/index.ts" }))
                .contains("application id")
        );
        assert!(
            base(json!({ "name": "A", "id": "ch.9up", "entry": "mobile/index.ts" }))
                .contains("application id")
        );
        assert!(
            base(json!({ "name": "A", "id": "ch.c9up.a", "entry": "nope.ts" }))
                .contains("does not exist")
        );
        assert!(base(
            json!({ "name": "A", "id": "ch.c9up.a", "entry": "mobile/index.ts", "build": 0 })
        )
        .contains("versionCode"));
        assert!(base(json!({ "name": "A", "id": "ch.c9up.a", "entry": "mobile/index.ts", "android": { "abis": ["mips"] } })).contains("mips"));
        assert!(base(json!({ "name": "A", "id": "ch.c9up.a", "entry": "mobile/index.ts", "android": { "permissions": ["A B"] } })).contains("permission"));
        assert!(parse_config(&json!({}), &root)
            .unwrap_err()
            .contains("no `mobile` block"));
    }

    #[test]
    fn copies_the_app_s_assets_folder_into_the_apk_on_every_run() {
        let root = project("assets");
        let config = |assets: &str| {
            parse_config(
                &json!({ "mobile": { "name": "A", "id": "ch.c9up.a", "entry": "mobile/index.ts", "assets": assets } }),
                &root,
            )
        };
        assert!(config("../up").unwrap_err().contains("inside the app"));
        assert!(config("nope").unwrap_err().contains("not a folder"));
        let from = root.join("art");
        std::fs::create_dir_all(from.join("sounds")).unwrap();
        std::fs::create_dir_all(from.join("sprites/koala")).unwrap();
        std::fs::write(from.join("sounds/purr.ogg"), b"purr").unwrap();
        std::fs::write(from.join("sprites/koala/atlas.png"), b"png").unwrap();
        std::fs::write(from.join(".DS_Store"), b"x").unwrap();
        let config = config("art").unwrap();
        assert_eq!(config.assets, Some(PathBuf::from("art")));
        let dir = root.join(".ream/android/app/src/main/assets");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ream-updates.json"), b"{}").unwrap();
        std::fs::create_dir_all(dir.join("old")).unwrap();
        std::fs::write(dir.join("old/gone.wav"), b"old").unwrap();

        app_assets(&root, &config, &dir).unwrap();
        let read = |p: &str| std::fs::read(dir.join(p)).ok();
        assert_eq!(read("sounds/purr.ogg"), Some(b"purr".to_vec()));
        assert_eq!(read("sprites/koala/atlas.png"), Some(b"png".to_vec()));
        // A hidden file stays out; ream-cli's own file stays in.
        assert_eq!(read(".DS_Store"), None);
        assert_eq!(read("ream-updates.json"), Some(b"{}".to_vec()));
        // What an earlier run copied and the folder no longer has goes, folder included.
        assert!(!dir.join("old").exists());

        // A file removed from the folder leaves the APK; a changed one is copied again.
        std::fs::remove_file(from.join("sounds/purr.ogg")).unwrap();
        std::fs::write(from.join("sprites/koala/atlas.png"), b"png2").unwrap();
        app_assets(&root, &config, &dir).unwrap();
        assert!(!dir.join("sounds").exists());
        assert_eq!(read("sprites/koala/atlas.png"), Some(b"png2".to_vec()));

        // ream-cli's own file is never written over.
        std::fs::write(from.join("ream-updates.json"), b"mine").unwrap();
        let clash = app_assets(&root, &config, &dir).unwrap_err();
        assert!(clash.contains("ream-updates.json"), "{clash}");
        assert_eq!(read("ream-updates.json"), Some(b"{}".to_vec()));
        std::fs::remove_file(from.join("ream-updates.json")).unwrap();

        // A folder aapt would leave out is named, not silently dropped.
        std::fs::create_dir_all(from.join("_drafts")).unwrap();
        std::fs::write(from.join("_drafts/a.png"), b"a").unwrap();
        assert!(app_assets(&root, &config, &dir)
            .unwrap_err()
            .contains("_drafts"));
        std::fs::remove_file(from.join("_drafts/a.png")).unwrap();
        std::fs::remove_dir(from.join("_drafts")).unwrap();

        // Without mobile.assets, only ream-cli's own file is left.
        let mut none = config;
        none.assets = None;
        app_assets(&root, &none, &dir).unwrap();
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(left, vec![std::ffi::OsString::from("ream-updates.json")]);
    }

    #[cfg(unix)]
    #[test]
    fn mobile_assets_follows_a_link_only_inside_the_app() {
        use std::os::unix::fs::symlink;
        let root = project("asset-links");
        let outside = temp("asset-links-outside");
        std::fs::write(outside.join("secret.txt"), b"secret").unwrap();
        let from = root.join("art");
        std::fs::create_dir_all(from.join("sounds")).unwrap();
        std::fs::create_dir_all(root.join("shared")).unwrap();
        std::fs::write(root.join("shared/logo.png"), b"logo").unwrap();
        let config = |assets: &str| {
            parse_config(
                &json!({ "mobile": { "name": "A", "id": "ch.c9up.a", "entry": "mobile/index.ts", "assets": assets } }),
                &root,
            )
            .unwrap()
        };
        let art = config("art");
        let dir = root.join(".ream/android/app/src/main/assets");
        std::fs::create_dir_all(&dir).unwrap();

        // A link to a file or a folder of the app is copied as what it names.
        symlink(root.join("shared/logo.png"), from.join("logo.png")).unwrap();
        symlink(root.join("shared"), from.join("shared")).unwrap();
        app_assets(&root, &art, &dir).unwrap();
        assert_eq!(std::fs::read(dir.join("logo.png")).unwrap(), b"logo");
        assert_eq!(std::fs::read(dir.join("shared/logo.png")).unwrap(), b"logo");

        // A link to a file out of the app is refused, by name.
        symlink(outside.join("secret.txt"), from.join("secret.txt")).unwrap();
        let file = app_assets(&root, &art, &dir).unwrap_err();
        assert!(
            file.contains("art/secret.txt") && file.contains("outside the app"),
            "{file}"
        );
        assert!(!dir.join("secret.txt").exists());
        std::fs::remove_file(from.join("secret.txt")).unwrap();

        // So is a link to a folder out of the app.
        symlink(&outside, from.join("leak")).unwrap();
        let folder = app_assets(&root, &art, &dir).unwrap_err();
        assert!(
            folder.contains("art/leak") && folder.contains("outside the app"),
            "{folder}"
        );
        assert!(!dir.join("leak").exists());
        std::fs::remove_file(from.join("leak")).unwrap();

        // A link back to a folder it is in is a cycle, named as one.
        symlink(&from, from.join("sounds/loop")).unwrap();
        let cycle = app_assets(&root, &art, &dir).unwrap_err();
        assert!(
            cycle.contains("sounds/loop") && cycle.contains("links back"),
            "{cycle}"
        );
        std::fs::remove_file(from.join("sounds/loop")).unwrap();

        // The folder mobile.assets names may not be a link out of the app either.
        symlink(&outside, root.join("elsewhere")).unwrap();
        let linked = app_assets(&root, &config("elsewhere"), &dir).unwrap_err();
        assert!(
            linked.contains("elsewhere") && linked.contains("outside the app"),
            "{linked}"
        );
        assert!(!dir.join("secret.txt").exists());
    }

    #[test]
    fn finds_the_fonts_in_mobile_assets_and_decodes_woff() {
        let root = project("fonts");
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        std::fs::create_dir_all(root.join("mobile/assets/fonts")).unwrap();
        std::fs::copy(
            fixtures.join("font.woff2"),
            root.join("mobile/assets/fonts/a.woff2"),
        )
        .unwrap();
        std::fs::copy(
            fixtures.join("font.woff"),
            root.join("mobile/assets/m.woff"),
        )
        .unwrap();
        std::fs::copy(fixtures.join("font.ttf"), root.join("mobile/assets/b.ttf")).unwrap();
        let config = parse_config(
            &json!({ "mobile": { "name": "A", "id": "ch.c9up.a", "entry": "mobile/index.ts", "assets": "mobile/assets" } }),
            &root,
        )
        .unwrap();
        let mut table = json!({ "version": 1, "properties": {}, "rules": [], "inert": [], "fonts": [
            // A path of the web app: found by the end it shares with the folder.
            { "family": "A", "weight": [200, 800], "italic": false, "src": ["/static/fonts/a.woff2"] },
            // A file elsewhere on the web is passed over for the next one.
            { "family": "B", "weight": [400, 400], "italic": false, "src": ["https://cdn.example/b.ttf", "b.ttf"] },
            { "family": "M", "weight": [700, 700], "italic": true, "src": ["m.woff?v=2"] },
            // Not in the folder: reported, left out.
            { "family": "Missing", "weight": [400, 400], "italic": false, "src": ["/fonts/nope.woff2"] },
        ] });
        let faces = font_faces(&root, &config, &mut table);
        let assets: Vec<&str> = faces.iter().map(|f| f.asset.as_str()).collect();
        assert_eq!(
            assets,
            [
                "orbit-fonts/fonts/a.woff2.ttf",
                "b.ttf",
                "orbit-fonts/m.woff.ttf"
            ]
        );
        assert_eq!(faces[0].weight, (200, 800));
        assert!(faces[2].italic);
        assert_eq!(
            table["fonts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["src"].clone())
                .collect::<Vec<_>>(),
            [
                json!("orbit-fonts/fonts/a.woff2.ttf"),
                json!("b.ttf"),
                json!("orbit-fonts/m.woff.ttf")
            ]
        );

        let dir = temp("fonts-apk");
        std::fs::create_dir_all(dir.join("orbit-fonts")).unwrap();
        std::fs::write(dir.join("orbit-fonts/old.ttf"), "from an earlier run").unwrap();
        app_assets(&root, &config, &dir).unwrap();
        font_assets(&dir, &faces).unwrap();
        let ttf = std::fs::read(fixtures.join("font.ttf")).unwrap();
        for decoded in ["orbit-fonts/fonts/a.woff2.ttf", "orbit-fonts/m.woff.ttf"] {
            let bytes = std::fs::read(dir.join(decoded)).unwrap();
            assert_eq!(&bytes[..4], &[0, 1, 0, 0], "{decoded}: a TrueType file");
            // As many tables as the font it was made from (WOFF2 rebuilds glyf: sizes differ).
            assert_eq!(bytes[4..6], ttf[4..6], "{decoded}");
        }
        assert!(!dir.join("orbit-fonts/old.ttf").exists());
        assert!(
            dir.join("b.ttf").exists(),
            "a TrueType file travels as the folder has it"
        );
        let list: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("orbit-fonts/fonts.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            list[0],
            json!({ "family": "A", "weight": [200, 800], "italic": false, "file": "orbit-fonts/fonts/a.woff2.ttf" })
        );
        // Copying the app's folder again leaves the fonts alone.
        app_assets(&root, &config, &dir).unwrap();
        assert!(dir.join("orbit-fonts/fonts.json").exists());
        // No face any more: the folder goes.
        font_assets(&dir, &[]).unwrap();
        assert!(!dir.join("orbit-fonts").exists());
        // A file that only says it is WOFF2 is an error, named.
        std::fs::write(root.join("mobile/assets/fonts/a.woff2"), "wOF2 but not").unwrap();
        let error = font_assets(&dir, &faces).unwrap_err();
        assert!(
            error.contains("a.woff2") && error.contains("WOFF2"),
            "{error}"
        );
        // The app's folder may not hold ream-cli's.
        std::fs::create_dir_all(root.join("mobile/assets/orbit-fonts")).unwrap();
        std::fs::write(root.join("mobile/assets/orbit-fonts/x.ttf"), "").unwrap();
        let clash = app_assets(&root, &config, &dir).unwrap_err();
        assert!(clash.contains("orbit-fonts"), "{clash}");
    }

    #[test]
    fn styles_come_from_tailwind_or_an_empty_table_without_it() {
        let root = project("styles");
        assert!(base_css(&root, "mobile/app.css").contains("does not exist"));
        std::fs::write(root.join("mobile/app.css"), "@import \"tailwindcss\";").unwrap();
        let mut config = parse_config(
            &json!({ "mobile": { "name": "A", "id": "ch.c9up.a", "entry": "mobile/index.ts", "css": "mobile/app.css" } }),
            &root,
        )
        .unwrap();
        assert_eq!(config.css, Some(PathBuf::from("mobile/app.css")));
        install(&root, "@c9up/orbit", json!({ "version": "0.1.4" }));
        let layout = Layout::new(&root).unwrap();
        // mobile.css without Tailwind installed is a mistake to name.
        assert!(styles(&layout, &config)
            .unwrap_err()
            .contains("Tailwind is not installed"));
        // Without either, the table is empty: every class reported unknown at run time.
        config.css = None;
        styles(&layout, &config).unwrap();
        let table: Value = serde_json::from_str(
            &std::fs::read_to_string(layout.ream.join("orbit-styles.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            table,
            json!({ "version": 1, "properties": {}, "rules": [], "inert": [] })
        );
    }

    fn base_css(root: &Path, css: &str) -> String {
        parse_config(
            &json!({ "mobile": { "name": "A", "id": "ch.c9up.a", "entry": "mobile/index.ts", "css": css } }),
            root,
        )
        .unwrap_err()
    }

    fn install(root: &Path, name: &str, pkg: Value) {
        let dir = root.join("node_modules").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("package.json"), pkg.to_string()).unwrap();
    }

    #[test]
    fn finds_native_packages_among_the_dependencies_direct_or_not() {
        let root = temp("natives");
        std::fs::write(
            root.join("package.json"),
            json!({ "dependencies": { "app-kit": "1" } }).to_string(),
        )
        .unwrap();
        install(
            &root,
            "app-kit",
            json!({ "dependencies": { "@c9up/orbit": "1", "plain": "1" } }),
        );
        install(&root, "plain", json!({}));
        install(
            &root,
            "@c9up/orbit",
            json!({ "reamNative": {
            "rust": [{ "manifest": "crates/host/Cargo.toml", "lib": "orbit_host" }],
            "android": { "java": "android/java", "cmake": { "file": "android/orbit.cmake", "link": "orbit_host_link" },
                         "jsi": [{ "header": "orbit_extra.h", "install": "orbit::extra::install" }] } } }),
        );
        let natives = native_packages(&root).unwrap();
        assert_eq!(natives.len(), 1);
        let orbit = &natives[0];
        assert_eq!(orbit.name, "@c9up/orbit");
        assert!(orbit
            .java
            .as_ref()
            .unwrap()
            .ends_with("node_modules/@c9up/orbit/android/java"));
        assert_eq!(orbit.rust[0].1, "orbit_host");
        assert_eq!(orbit.cmake.as_ref().unwrap().1, "orbit_host_link");
        assert_eq!(orbit.jsi[0].header, "orbit_extra.h");
        assert_eq!(orbit.jsi[0].install, "orbit::extra::install");
        // Written into C++: a header path and a qualified name, nothing else.
        for (jsi, error) in [
            (
                json!([{ "header": "x.h", "install": "a::b(); evil" }]),
                "C++ function",
            ),
            (
                json!([{ "header": "../x.h", "install": "a::install" }]),
                "C++ function",
            ),
            (
                json!([{ "header": "x.h\"\n#include <y", "install": "a::install" }]),
                "C++ function",
            ),
            (json!([{ "header": "x.h" }]), "install is required"),
        ] {
            install(
                &root,
                "@c9up/orbit",
                json!({ "reamNative": { "android": { "jsi": jsi } } }),
            );
            let got = native_packages(&root).unwrap_err();
            assert!(got.contains(error), "{got}");
        }
        // React Native's TurboModules: named, with what replaces them.
        for gone in [
            json!({ "specs": "specs" }),
            json!({ "android": { "cxxModules": [{ "name": "NativeOrbit", "header": "NativeOrbit.h" }] } }),
        ] {
            install(&root, "@c9up/orbit", json!({ "reamNative": gone }));
            let got = native_packages(&root).unwrap_err();
            assert!(got.contains("reamNative.android.jsi"), "{got}");
        }
    }

    #[test]
    fn a_native_path_cannot_leave_its_package() {
        let root = temp("escape");
        std::fs::write(
            root.join("package.json"),
            json!({ "dependencies": { "evil": "1" } }).to_string(),
        )
        .unwrap();
        install(
            &root,
            "evil",
            json!({ "reamNative": { "android": { "java": "../../../etc" } } }),
        );
        assert!(native_packages(&root)
            .unwrap_err()
            .contains("inside the package"));
        install(
            &root,
            "evil",
            json!({ "reamNative": { "android": { "cmake": { "file": "x.cmake", "link": "a(b)" } } } }),
        );
        assert!(native_packages(&root)
            .unwrap_err()
            .contains("CMake function"));
    }

    #[test]
    fn reads_a_packages_android_library_and_modules() {
        let root = temp("modules");
        std::fs::write(
            root.join("package.json"),
            json!({ "dependencies": { "@c9up/orbit-clipboard": "1" } }).to_string(),
        )
        .unwrap();
        install(
            &root,
            "@c9up/orbit-clipboard",
            json!({ "reamNative": { "android": { "gradle": "android",
                "modules": { "OrbitClipboard": "com.c9up.orbit.clipboard.OrbitClipboardModule" } } } }),
        );
        let natives = native_packages(&root).unwrap();
        let clipboard = &natives[0];
        assert!(clipboard
            .gradle
            .as_ref()
            .unwrap()
            .ends_with("node_modules/@c9up/orbit-clipboard/android"));
        assert_eq!(
            clipboard.modules,
            vec![(
                "OrbitClipboard".to_string(),
                "com.c9up.orbit.clipboard.OrbitClipboardModule".to_string()
            )]
        );
        assert_eq!(
            gradle_project("@c9up/orbit-clipboard"),
            ":c9up-orbit-clipboard"
        );
        assert_eq!(gradle_project("plain"), ":plain");
        for (modules, error) in [
            (
                json!({ "OrbitClipboard": "Clip(); evil" }),
                "is not package.Class",
            ),
            (json!({ "OrbitClipboard": "Clip" }), "is not package.Class"),
            (
                json!({ "Orbit Clipboard": "a.Clip" }),
                "is not a module name",
            ),
            (json!(["a.Clip"]), "must map JS names"),
        ] {
            install(
                &root,
                "@c9up/orbit-clipboard",
                json!({ "reamNative": { "android": { "modules": modules } } }),
            );
            let got = native_packages(&root).unwrap_err();
            assert!(got.contains(error), "{got}");
        }
        install(
            &root,
            "@c9up/orbit-clipboard",
            json!({ "reamNative": { "android": { "gradle": "../elsewhere" } } }),
        );
        assert!(native_packages(&root)
            .unwrap_err()
            .contains("inside the package"));
    }

    #[test]
    fn generates_the_android_project_from_the_config_and_the_natives() {
        let root = project("generate");
        let orbit = root.join("node_modules/@c9up/orbit");
        install(
            &root,
            "hermes-compiler",
            json!({ "version": "250829098.0.17" }),
        );
        let natives = vec![
            NativePackage {
                name: "@c9up/atom".into(),
                cmake: Some((
                    root.join("node_modules/@c9up/atom/android/atom.cmake"),
                    "atom_link".into(),
                )),
                jsi: vec![JsiInstall {
                    header: "atom_jsi.h".into(),
                    install: "atom::install".into(),
                }],
                ..NativePackage::default()
            },
            NativePackage {
                name: "@c9up/orbit".into(),
                rust: vec![(
                    orbit.join("crates/orbit-host/Cargo.toml"),
                    "orbit_host".into(),
                )],
                java: Some(orbit.join("android/src/main/java")),
                cmake: Some((orbit.join("android/orbit.cmake"), "orbit_host_link".into())),
                initializer: Some("com.c9up.orbit.Probe.start".into()),
                gradle: Some(orbit.join("android")),
                ..NativePackage::default()
            },
            NativePackage {
                name: "@c9up/orbit-clipboard".into(),
                gradle: Some(root.join("node_modules/@c9up/orbit-clipboard/android")),
                modules: vec![(
                    "OrbitClipboard".into(),
                    "com.c9up.orbit.clipboard.OrbitClipboardModule".into(),
                )],
                ..NativePackage::default()
            },
        ];
        let config = MobileConfig {
            name: "Tessel & co".into(),
            id: "ch.c9up.tessel".into(),
            entry: "mobile/index.ts".into(),
            version: "1.2.0".into(),
            build: 7,
            icon: None,
            permissions: vec!["android.permission.CAMERA".into()],
            abis: vec!["arm64-v8a".into()],
            signing: Some(Signing {
                keystore: "release.keystore".into(),
                alias: "release".into(),
            }),
            updates: None,
            css: None,
            assets: None,
        };
        let layout = layout_at(&root);
        // What a build on React Native left: gone with the next generation.
        std::fs::create_dir_all(layout.android.join("specs")).unwrap();
        std::fs::write(layout.ream.join("metro.config.cjs"), "").unwrap();
        generate(&layout, &config, &natives, "27.1.12297006").unwrap();
        assert!(!layout.android.join("specs").exists());
        assert!(!layout.ream.join("metro.config.cjs").exists());
        let read = |p: &str| std::fs::read_to_string(layout.android.join(p)).unwrap();
        let app = read("app/build.gradle");
        assert!(app.contains("applicationId \"ch.c9up.tessel\""));
        let main = read("app/src/main/java/ch/c9up/tessel/MainApplication.kt");
        // No React Native anywhere in the project.
        for file in [
            "settings.gradle",
            "build.gradle",
            "gradle.properties",
            "app/build.gradle",
            "app/src/main/java/ch/c9up/tessel/MainApplication.kt",
            "app/src/main/java/ch/c9up/tessel/MainActivity.kt",
            "app/src/main/jni/CMakeLists.txt",
        ] {
            let text = read(file).to_lowercase();
            assert!(!text.contains("react"), "{file}:\n{text}");
        }
        // Hermes from Maven, the compiler's release; the ABIs the config names.
        assert!(
            app.contains("implementation(\"com.facebook.hermes:hermes-android:250829098.0.17\")")
        );
        assert!(app.contains("abiFilters \"arm64-v8a\""));
        assert!(app.contains("prefab true"));
        assert!(app.contains("noCompress += [\"hbc\"]"));
        // The JS starts from the Application, after the packages' hooks.
        let hook = main.find("com.c9up.orbit.Probe.start(this)").unwrap();
        let start = main.find("JsHost.start(").unwrap();
        assert!(hook < start);
        assert!(main.contains("file = null,"), "{main}");
        assert!(main
            .contains("if (BuildConfig.DEBUG) \"http://localhost:8081/index.bundle\" else null"));
        assert!(app.contains("versionCode 7"));
        assert!(app.contains("android/src/main/java\""));
        assert!(app.contains("REAM_RUST_DIR="));
        assert!(app.contains("signingConfig signingConfigs.release"));
        assert!(app.contains("System.getenv(\"REAM_ANDROID_STORE_PASSWORD\")"));
        assert!(read("app/src/main/AndroidManifest.xml").contains("android.permission.CAMERA"));
        assert!(read("app/src/main/res/values/strings.xml").contains("Tessel &amp; co"));
        assert!(
            read("app/src/main/res/values-night/styles.xml").contains("DeviceDefault.NoActionBar")
        );
        let activity = read("app/src/main/java/ch/c9up/tessel/MainActivity.kt");
        assert!(activity.starts_with("// Generated"));
        assert!(
            activity.contains("class MainActivity : OrbitActivity()"),
            "{activity}"
        );
        // Each package's CMake, then its JSI functions in the app's library.
        let cmake = read("app/src/main/jni/CMakeLists.txt");
        assert!(cmake.contains("orbit.cmake\")\norbit_host_link(${CMAKE_PROJECT_NAME})"));
        assert!(cmake.contains("atom.cmake\")\natom_link(${CMAKE_PROJECT_NAME})"));
        let installs = read("app/src/main/jni/orbit_app.cpp");
        assert!(installs.contains("#include <atom_jsi.h>"), "{installs}");
        assert!(
            installs
                .contains("void installApp(facebook::jsi::Runtime& rt) {\n  atom::install(rt);\n"),
            "{installs}"
        );
        assert!(layout.ream.join("bundle.mjs").is_file());
        // The packages' Android libraries, under the names their own
        // build.gradle use for each other (`project(":c9up-orbit")`).
        let settings = read("settings.gradle");
        assert!(
            settings
                .contains("include \":c9up-orbit\"\nproject(\":c9up-orbit\").projectDir = file(\""),
            "{settings}"
        );
        assert!(
            settings.contains("node_modules/@c9up/orbit-clipboard/android\")"),
            "{settings}"
        );
        assert!(app.contains("    implementation project(\":c9up-orbit\")\n    implementation project(\":c9up-orbit-clipboard\")\n"), "{app}");
        // Their modules, registered before the JS starts.
        let register = main
            .find("com.c9up.orbit.modules.OrbitModules.register(\"OrbitClipboard\") { com.c9up.orbit.clipboard.OrbitClipboardModule(it) }")
            .unwrap();
        assert!(hook < register && register < start);
        assert!(!app.contains("{{"));
        assert!(!settings.contains("{{"));
        assert!(!main.contains("{{"));
        // One name, one module: JS reaches a module by its name alone.
        let clipboard = |name: &str| NativePackage {
            name: name.into(),
            modules: vec![("OrbitClipboard".into(), "x.Clip".into())],
            ..NativePackage::default()
        };
        let twice = vec![
            NativePackage {
                name: "@c9up/orbit".into(),
                ..NativePackage::default()
            },
            clipboard("@c9up/orbit-clipboard"),
            clipboard("other-clipboard"),
        ];
        assert!(generate(&layout, &config, &twice, "27.1.12297006")
            .unwrap_err()
            .contains("native module \"OrbitClipboard\""));
        // Unchanged inputs leave the files alone (Gradle's up-to-date checks).
        let before = std::fs::metadata(layout.android.join("app/build.gradle"))
            .unwrap()
            .modified()
            .unwrap();
        generate(&layout, &config, &natives, "27.1.12297006").unwrap();
        let after = std::fs::metadata(layout.android.join("app/build.gradle"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(before, after);
        // A new id replaces the activity's package; the old one goes.
        let renamed = MobileConfig {
            id: "ch.c9up.other".into(),
            ..config
        };
        generate(&layout, &renamed, &natives, "27.1.12297006").unwrap();
        assert!(layout
            .android
            .join("app/src/main/java/ch/c9up/other/MainActivity.kt")
            .exists());
        assert!(!layout
            .android
            .join("app/src/main/java/ch/c9up/tessel")
            .exists());
        let config = renamed;
        // A generated file the repository replaced with a link is refused, and
        // the file it points to is left alone.
        #[cfg(unix)]
        {
            let elsewhere = root.join("elsewhere.txt");
            std::fs::write(&elsewhere, "not a gradle file\n").unwrap();
            let gradle = layout.android.join("app/build.gradle");
            std::fs::remove_file(&gradle).unwrap();
            std::os::unix::fs::symlink(&elsewhere, &gradle).unwrap();
            let refused = generate(&layout, &config, &natives, "27.1.12297006").unwrap_err();
            assert!(refused.contains("symbolic link"), "{refused}");
            assert_eq!(
                std::fs::read_to_string(&elsewhere).unwrap(),
                "not a gradle file\n"
            );
            std::fs::remove_file(&gradle).unwrap();
        }
        // Without orbit there is nothing to render with.
        assert!(generate(&layout, &config, &[], "27")
            .unwrap_err()
            .contains("@c9up/orbit"));
    }

    #[test]
    fn explains_an_install_the_phone_refused() {
        assert!(install_failure(
            "Failure [INSTALL_FAILED_USER_RESTRICTED: Install canceled by user]"
        )
        .contains("Install via USB"));
        assert!(install_failure("INSTALL_FAILED_UPDATE_INCOMPATIBLE").contains("adb uninstall"));
    }

    #[test]
    fn tells_a_refused_activity_start_from_a_started_one() {
        assert_eq!(
            start_failure(
                true,
                "Starting: Intent { cmp=ch.c9up.tessel/.MainActivity }\n"
            ),
            None
        );
        // `am` exits 0 on some Android versions when it refuses the start.
        let missing = "Starting: Intent { cmp=ch.c9up.tessel/.MainActivity }\nError type 3\n\
                       Error: Activity class {ch.c9up.tessel/ch.c9up.tessel.MainActivity} does not exist.\n";
        assert!(start_failure(true, missing).unwrap().contains(
            "Activity class {ch.c9up.tessel/ch.c9up.tessel.MainActivity} does not exist"
        ));
        assert!(start_failure(
            true,
            "java.lang.SecurityException: Permission Denial: starting Intent"
        )
        .unwrap()
        .contains("Permission Denial"));
        assert!(
            start_failure(false, "adb: device 'emulator-5554' not found\n")
                .unwrap()
                .contains("not found")
        );
        assert_eq!(start_failure(false, "").unwrap(), "adb gave no message");
        // The shell command's own report of an exception, and its binder one.
        assert!(start_failure(
            true,
            "Starting: Intent { cmp=ch.c9up.tessel/.MainActivity }\n\n\
             Exception occurred while executing 'start':\n\
             java.lang.SecurityException: Permission Denial: starting Intent\n\
             \tat com.android.server.am.ActivityManagerService.startActivity(Unknown Source)\n"
        )
        .unwrap()
        .contains("Permission Denial"));
        assert!(start_failure(true, "Remote exception: android.os.DeadObjectException").is_some());
    }

    #[test]
    fn an_app_id_containing_exception_does_not_make_a_start_refused() {
        for id in ["com.example.exception", "com.example.NoException"] {
            assert_eq!(
                start_failure(
                    true,
                    &format!("Starting: Intent {{ cmp={id}/.MainActivity }}\n")
                ),
                None,
                "{id}"
            );
            let missing = format!(
                "Starting: Intent {{ cmp={id}/.MainActivity }}\nError type 3\n\
                 Error: Activity class {{{id}/{id}.MainActivity}} does not exist.\n"
            );
            assert!(start_failure(true, &missing)
                .unwrap()
                .contains("does not exist"));
        }
    }

    /// The lines `bundle.mjs serve` prints over two successful builds, with
    /// a stand-in esbuild and an adb whose `am start` prints `says` and
    /// exits `exit`.
    #[cfg(unix)]
    fn served_lines(name: &str, says: &str, exit: i32) -> Vec<String> {
        use std::io::BufRead;
        use std::os::unix::fs::PermissionsExt;
        let root = temp(name);
        std::fs::write(root.join("package.json"), "{}").unwrap();
        std::fs::create_dir_all(root.join("node_modules/esbuild")).unwrap();
        // Builds twice, as a save after the first build would.
        std::fs::write(
            root.join("node_modules/esbuild/index.js"),
            "exports.context = async (config) => ({\n\
             \tasync watch() {\n\
             \t\tconst ends = [];\n\
             \t\tconst build = { onStart() {}, onResolve() {}, onEnd(end) { ends.push(end); } };\n\
             \t\tfor (const plugin of config.plugins) plugin.setup(build);\n\
             \t\tfor (let i = 0; i < 2; i++) for (const end of ends) end({ errors: [], outputFiles: [] });\n\
             \t},\n\
             \tdispose() {},\n\
             });\n",
        )
        .unwrap();
        std::fs::write(root.join("says.txt"), says).unwrap();
        let adb = root.join("adb");
        std::fs::write(
            &adb,
            format!(
                "#!/bin/sh\ncase \"$*\" in *\" am start \"*) cat '{}' >&2; exit {exit};; esac\nexit 0\n",
                root.join("says.txt").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&adb, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(root.join("bundle.mjs"), T_BUNDLER).unwrap();
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let options = json!({
            "mode": "serve", "root": root, "entry": "mobile/index.ts",
            "styles": root.join("styles.json"), "out": root.join(".ream/dev/index.bundle"),
            "dev": true, "port": port, "adb": adb, "serial": "emulator-5554",
            "id": "ch.c9up.tessel", "activity": "ch.c9up.tessel/.MainActivity",
        });
        let mut server = Command::new("node")
            .current_dir(&root)
            .arg(root.join("bundle.mjs"))
            .arg(options.to_string())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = server.stdout.take().unwrap();
        let (sender, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
            {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        // The server keeps running: read until both builds are reported.
        let mut seen = Vec::new();
        while seen
            .iter()
            .filter(|l: &&String| l.starts_with("ream:"))
            .count()
            < 2
        {
            match lines.recv_timeout(std::time::Duration::from_secs(20)) {
                Ok(line) => seen.push(line),
                Err(_) => break,
            }
        }
        let _ = server.kill();
        let _ = server.wait();
        seen
    }

    #[cfg(unix)]
    #[test]
    fn a_debug_run_reports_ready_and_reloaded_only_once_the_app_started() {
        let lines = served_lines(
            "serve-started",
            "Starting: Intent { cmp=ch.c9up.tessel/.MainActivity }\n",
            0,
        );
        assert_eq!(lines, ["ream:ready", "ream:rebuilt"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_debug_run_reports_ready_for_an_app_id_containing_exception() {
        let lines = served_lines(
            "serve-exception-id",
            "Starting: Intent { cmp=com.example.exception/.MainActivity }\n",
            0,
        );
        assert_eq!(lines, ["ream:ready", "ream:rebuilt"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_debug_run_reports_a_start_the_device_refused_with_adb_s_message() {
        let lines = served_lines(
            "serve-refused",
            "Error type 3\nError: Activity class {ch.c9up.tessel/ch.c9up.tessel.MainActivity} does not exist.\n",
            0,
        );
        let markers: Vec<&String> = lines.iter().filter(|l| l.starts_with("ream:")).collect();
        assert_eq!(markers, ["ream:unlaunched", "ream:unlaunched"]);
        assert!(lines.iter().any(|l| l.contains("does not exist")));

        let lines = served_lines(
            "serve-denied",
            "java.lang.SecurityException: Permission Denial: starting Intent\n",
            0,
        );
        let markers: Vec<&String> = lines.iter().filter(|l| l.starts_with("ream:")).collect();
        assert_eq!(markers, ["ream:unlaunched", "ream:unlaunched"]);
        assert!(lines.iter().any(|l| l.contains("Permission Denial")));

        let lines = served_lines("serve-gone", "adb: device 'emulator-5554' not found\n", 1);
        let markers: Vec<&String> = lines.iter().filter(|l| l.starts_with("ream:")).collect();
        assert_eq!(markers, ["ream:unlaunched", "ream:unlaunched"]);
        assert!(lines.iter().any(|l| l.contains("not found")));
    }

    /// The public key of a fixed seed.
    fn public_key() -> String {
        let key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        base64::engine::general_purpose::STANDARD.encode(key.verifying_key().to_bytes())
    }

    #[test]
    fn reads_the_update_server_and_refuses_an_unsafe_one() {
        let root = project("updates");
        let parse = |updates: Value| {
            parse_config(
                &json!({ "mobile": { "name": "A", "id": "ch.c9up.a", "entry": "mobile/index.ts", "updates": updates } }),
                &root,
            )
        };
        let config = parse(
            json!({ "url": "https://api.example.com/__robledo/", "publicKey": public_key() }),
        )
        .unwrap();
        let updates = config.updates.unwrap();
        assert_eq!(updates.url, "https://api.example.com/__robledo");
        assert_eq!(updates.directory, PathBuf::from("robledo"));
        assert!(parse(
            json!({ "url": "http://localhost:3333/__robledo", "publicKey": public_key() })
        )
        .is_ok());
        assert!(parse(
            json!({ "url": "http://10.0.2.2:3333/__robledo", "publicKey": public_key() })
        )
        .is_ok());
        assert!(parse(
            json!({ "url": "http://api.example.com/__robledo", "publicKey": public_key() })
        )
        .unwrap_err()
        .contains("https"));
        assert!(
            parse(json!({ "url": "http://localhost.evil.com/x", "publicKey": public_key() }))
                .is_err()
        );
        assert!(parse(json!({ "url": "https://x", "publicKey": "AAAA" }))
            .unwrap_err()
            .contains("Ed25519"));
    }

    #[test]
    fn the_runtime_version_follows_hermes_and_the_native_packages() {
        let root = temp("runtime");
        let layout = layout_at(&root);
        let hermes = |version: &str| {
            install(&root, "@c9up/orbit", json!({}));
            install(&root, "hermes-compiler", json!({ "version": version }));
        };
        hermes("250829098.0.17");
        let native = |name: &str, version: &str| NativePackage {
            name: name.into(),
            version: version.into(),
            ..NativePackage::default()
        };
        let a = runtime_version(
            &layout,
            &[
                native("@c9up/orbit", "0.1.0"),
                native("@c9up/robledo", "0.1.0"),
            ],
        );
        assert_eq!(a.len(), 16);
        // The order natives are found in does not matter.
        assert_eq!(
            a,
            runtime_version(
                &layout,
                &[
                    native("@c9up/robledo", "0.1.0"),
                    native("@c9up/orbit", "0.1.0")
                ]
            )
        );
        assert_ne!(
            a,
            runtime_version(
                &layout,
                &[
                    native("@c9up/orbit", "0.1.1"),
                    native("@c9up/robledo", "0.1.0")
                ]
            )
        );
        // Another Hermes: another bytecode format, so another runtime.
        hermes("250829098.0.18");
        assert_ne!(
            a,
            runtime_version(
                &layout,
                &[
                    native("@c9up/orbit", "0.1.0"),
                    native("@c9up/robledo", "0.1.0")
                ]
            )
        );
    }

    #[test]
    fn wires_the_package_that_picks_the_bundle_and_writes_the_update_config() {
        let root = project("provider");
        let layout = layout_at(&root);
        let orbit = NativePackage {
            name: "@c9up/orbit".into(),
            ..NativePackage::default()
        };
        let robledo = NativePackage {
            name: "@c9up/robledo".into(),
            version: "0.1.0".into(),
            bundle_provider: Some("com.c9up.robledo.Robledo.bundleFile".into()),
            ..NativePackage::default()
        };
        let mut config = parse_config(
            &json!({ "mobile": { "name": "A", "id": "ch.c9up.a", "entry": "mobile/index.ts",
                                 "updates": { "url": "https://x.example/__robledo", "publicKey": public_key() } } }),
            &root,
        )
        .unwrap();
        let natives = vec![orbit, robledo];
        let before = now_seconds().unwrap();
        generate(&layout, &config, &natives, "27").unwrap();
        let after = now_seconds().unwrap();
        let app = std::fs::read_to_string(
            layout
                .android
                .join("app/src/main/java/ch/c9up/a/MainApplication.kt"),
        )
        .unwrap();
        assert!(app.contains(
            "file = com.c9up.robledo.Robledo.bundleFile(this).takeUnless { BuildConfig.DEBUG },"
        ));
        let written: Value = serde_json::from_str(
            &std::fs::read_to_string(layout.android.join("app/src/main/assets/ream-updates.json"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(written["url"], "https://x.example/__robledo");
        assert_eq!(
            written["runtimeVersion"],
            runtime_version(&layout, &natives)
        );
        assert_eq!(written["platform"], "android");
        // robledo's store-release floor: when this build ran, a number of
        // seconds (robledo refuses anything else).
        let embedded = written["embeddedCreatedAt"].as_u64().unwrap();
        assert!((before..=after).contains(&embedded));
        // robledo's app check: the applicationId the Gradle build installs as.
        assert_eq!(written["appId"], "ch.c9up.a");
        let gradle = std::fs::read_to_string(layout.android.join("app/build.gradle")).unwrap();
        assert!(gradle.contains("applicationId \"ch.c9up.a\""));
        // https: no cleartext allowance.
        assert!(!layout
            .android
            .join("app/src/main/res/xml/ream_network_security.xml")
            .exists());
        // Updates turned off: the config goes, the app's own bundle runs.
        config.updates = None;
        generate(&layout, &config, &natives, "27").unwrap();
        assert!(!layout
            .android
            .join("app/src/main/assets/ream-updates.json")
            .exists());
        // Two packages picking the bundle: refused.
        let twice = vec![
            NativePackage {
                name: "@c9up/orbit".into(),
                ..NativePackage::default()
            },
            NativePackage {
                name: "a".into(),
                bundle_provider: Some("a.B.c".into()),
                ..NativePackage::default()
            },
            NativePackage {
                name: "b".into(),
                bundle_provider: Some("b.C.d".into()),
                ..NativePackage::default()
            },
        ];
        assert!(generate(&layout, &config, &twice, "27")
            .unwrap_err()
            .contains("keep one"));
    }

    /// The app config a build writes and a manifest `android:publish` signs,
    /// byte for byte. robledo-client (`parse_config`, `parse_manifest`,
    /// `Store::begin`) accepts this exact pair, refuses the manifest for an app
    /// with another id, and refuses it under a store build made after it: a
    /// change to either encoding fails here before installed apps refuse it.
    const SIGNED_CONFIG: &str = r#"{"url":"https://x.example/__robledo","publicKey":"6kpsY+KcUgq+9VB7Ey7F+ZVHdq6+vnuSQh7qaRRG0iw=","runtimeVersion":"rt1","platform":"android","embeddedCreatedAt":1780000000,"appId":"ch.c9up.a"}"#;
    const SIGNED_MANIFEST: &str = r#"{"id":"1780272000-1e6ed65d","createdAt":1780272000,"appId":"ch.c9up.a","runtimeVersion":"rt1","platform":"android","launch":"index.android.bundle","files":[{"path":"index.android.bundle","sha256":"1e6ed65d77d6364eeaed5a745ba5c4985ae2b700dd85d7cf7f027bdf294a33fc","size":6}]}"#;
    const SIGNED_SIGNATURE: &str =
        "EDhmtsDSSXtlABe7qqxxo2F1jcLLtZXNZpFxqE3CRgK5ejXwg7Y7xK3ZM9NKBmwcY5O9mK4136xGAHg+1X+JBw==";

    #[test]
    fn writes_and_signs_what_robledo_checks_against_replay_and_other_apps() {
        use ed25519_dalek::{Signer, Verifier};
        let root = project("signed");
        let config = parse_config(
            &json!({ "mobile": { "name": "A", "id": "ch.c9up.a", "entry": "mobile/index.ts",
                                 "updates": { "url": "https://x.example/__robledo", "publicKey": public_key() } } }),
            &root,
        )
        .unwrap();
        let updates = config.updates.as_ref().unwrap();
        let app_config = updates_config_json(&config, updates, "rt1", 1_780_000_000).to_string();
        assert_eq!(app_config, SIGNED_CONFIG);

        let bundle = b"bundle";
        let digest = hex(&Sha256::digest(bundle));
        let files =
            vec![json!({ "path": "index.android.bundle", "sha256": digest, "size": bundle.len() })];
        let id = format!("1780272000-{}", digest.get(..8).unwrap());
        let manifest = update_manifest(&id, 1_780_272_000, &config.id, "rt1", files);
        let key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let signature = key.sign(manifest.as_bytes());
        assert_eq!(manifest, SIGNED_MANIFEST);
        assert_eq!(
            base64::engine::general_purpose::STANDARD.encode(signature.to_bytes()),
            SIGNED_SIGNATURE
        );

        // What the phone does with them: the signature covers the manifest's
        // exact bytes, checked against the key the build wrote.
        let app: Value = serde_json::from_str(&app_config).unwrap();
        let public: [u8; 32] = base64::engine::general_purpose::STANDARD
            .decode(app["publicKey"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        ed25519_dalek::VerifyingKey::from_bytes(&public)
            .unwrap()
            .verify(manifest.as_bytes(), &signature)
            .unwrap();
        let signed: Value = serde_json::from_str(&manifest).unwrap();
        assert_eq!(signed["appId"], app["appId"]);
        assert!(signed["createdAt"].as_u64().unwrap() > app["embeddedCreatedAt"].as_u64().unwrap());
    }

    #[test]
    fn generates_an_update_key_readable_by_its_owner_only() {
        let dir = temp("keygen");
        let path = dir.join("robledo.key");
        let path_text = path.to_string_lossy().to_string();
        run_generate_update_key(Some(&path_text), false).unwrap();
        let seed = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(seed.trim())
                .unwrap()
                .len(),
            32
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert!(run_generate_update_key(Some(&path_text), false)
            .unwrap_err()
            .contains("--force"));
        assert!(signing_key(&path).is_ok());
    }

    #[test]
    fn finds_the_newest_ndk_under_the_sdk() {
        let home = temp("ndk");
        for v in ["26.3.11579264", "27.1.12297006", "27.0.9"] {
            std::fs::create_dir_all(home.join("Android/Sdk/ndk").join(v)).unwrap();
        }
        let none = |_: &str| None;
        assert!(find_ndk(&none, Some(home.clone()))
            .unwrap()
            .ends_with("27.1.12297006"));
        let env_home = home
            .join("Android/Sdk/ndk/26.3.11579264")
            .to_string_lossy()
            .to_string();
        let set = move |k: &str| (k == "ANDROID_NDK_HOME").then(|| env_home.clone());
        assert!(find_ndk(&set, Some(home.clone()))
            .unwrap()
            .ends_with("26.3.11579264"));
        let missing = |k: &str| (k == "ANDROID_NDK_HOME").then(|| "/nope".to_string());
        assert!(find_ndk(&missing, None)
            .unwrap_err()
            .contains("ANDROID_NDK_HOME"));
        assert!(find_ndk(&none, Some(temp("no-ndk")))
            .unwrap_err()
            .contains("No Android NDK"));
    }
}
