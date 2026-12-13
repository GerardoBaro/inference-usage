//! User-defined custom providers.
//!
//! Custom providers are declared in `$XDG_CONFIG_HOME/inference-usage/providers.toml`
//! (default `~/.config/inference-usage/providers.toml`) and managed with the
//! interactive `inference-usage add` command. They are intentionally minimal:
//! a health check that verifies the API key with one authenticated GET request.
//! Usage/billing metrics stay hardcoded per provider.
//!
//! Built-in providers can also be given credentials through the same file
//! (`[credentials]` table), used as a fallback when the environment variable is
//! not set. The file is written with 0600 permissions because it holds secrets.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;

use comfy_table::{Cell, Table};
use serde::{Deserialize, Serialize};

use crate::providers::{self, ProviderResult, Row};

/// Built-in provider ids. In the wizard, choosing one stores its credentials
/// in the config instead of creating a custom entry.
pub const BUILTIN_NAMES: &[&str] = &[
    "openrouter",
    "ollama",
    "opencode-go",
    "opencode-zen",
    "cerebras",
    "deepseek",
];

/// Env var names each built-in reads for credentials, in lookup order.
const BUILTIN_CREDENTIALS: &[(&str, &[&str])] = &[
    (
        "openrouter",
        &["OPENROUTER_API_KEY", "OPENROUTER_MANAGEMENT_KEY"],
    ),
    ("ollama", &["OLLAMA_API_KEY"]),
    ("opencode-go", &["OPENCODE_GO_API_KEY", "OPENCODE_API_KEY"]),
    (
        "opencode-zen",
        &[
            "OPENCODE_ZEN_API_KEY",
            "OPENCODE_API_KEY",
            "OPENCODE_CONSOLE_COOKIE",
            "OPENCODE_WORKSPACE_ID",
        ],
    ),
    ("cerebras", &["CEREBRAS_API_KEY"]),
    ("deepseek", &["DEEPSEEK_API_KEY"]),
];

fn builtin_credential_vars(id: &str) -> Option<&'static [&'static str]> {
    BUILTIN_CREDENTIALS
        .iter()
        .find(|(n, _)| *n == id)
        .map(|(_, vars)| *vars)
}

/// Outcome of the wizard: either a new custom provider entry, or credentials
/// to store for a built-in provider.
enum AddOutcome {
    Custom(CustomProvider),
    Builtin {
        id: String,
        creds: Vec<(String, String)>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CustomProvider {
    /// Lowercase id used with `--only` (e.g. `groq`).
    pub name: String,
    /// Display name shown in the report (e.g. `Groq`).
    pub label: String,
    /// Environment variable that holds the API key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_env: Option<String>,
    /// API key stored directly in the config file. The env var (if set) takes precedence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// URL to GET with `Authorization: Bearer <key>` to verify the key.
    pub check_url: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ProvidersFile {
    /// API keys for built-in providers, keyed by env var name (e.g. OPENROUTER_API_KEY).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    credentials: BTreeMap<String, String>,
    #[serde(rename = "provider", default, skip_serializing_if = "Vec::is_empty")]
    providers: Vec<CustomProvider>,
}

/// Path of the user config file.
pub fn config_path() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg)
                .join("inference-usage")
                .join("providers.toml");
        }
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".config")
        .join("inference-usage")
        .join("providers.toml")
}

/// Precedence: environment variable (first match in `names`), then the
/// `[credentials]` table of the user config written by `inference-usage add`.
pub(crate) fn stored_credential(names: &[&str]) -> Option<String> {
    stored_credential_in(&config_path(), names)
}

fn stored_credential_in(path: &std::path::Path, names: &[&str]) -> Option<String> {
    let contents = fs::read_to_string(path).ok()?;
    let parsed: ProvidersFile = toml::from_str(&contents).ok()?;
    names
        .iter()
        .find_map(|n| parsed.credentials.get(*n).cloned())
}

/// Load custom providers from the user config. On any error, print a warning
/// to stderr and return an empty list (built-ins still work).
pub fn load() -> Vec<CustomProvider> {
    load_from(&config_path())
}

fn load_from(path: &PathBuf) -> Vec<CustomProvider> {
    match read_file_strict(path) {
        Ok(file) => file.providers,
        Err(e) => {
            eprintln!("warning: {e}");
            Vec::new()
        }
    }
}

/// Read and parse the config strictly: an existing-but-broken file is an error
/// (so saving never silently discards hand-written entries).
fn read_file_strict(path: &PathBuf) -> Result<ProvidersFile, String> {
    match fs::read_to_string(path) {
        Ok(contents) => {
            toml::from_str(&contents).map_err(|e| format!("ignoring {}: {e}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ProvidersFile::default()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// Insert or replace a provider in the config file. Returns an error instead of
/// touching the file when the existing file exists but cannot be parsed (so we
/// never silently discard hand-written entries).
pub fn save(provider: &CustomProvider) -> Result<PathBuf, String> {
    let path = config_path();
    let mut file = read_file_strict(&path)?;
    if let Some(slot) = file.providers.iter_mut().find(|p| p.name == provider.name) {
        *slot = provider.clone();
    } else {
        file.providers.push(provider.clone());
    }
    write_file(&path, &file)
}

/// Store credentials for built-in providers in the `[credentials]` table.
/// Environment variables take precedence at lookup time.
pub(crate) fn save_credentials(pairs: &[(String, String)]) -> Result<PathBuf, String> {
    let path = config_path();
    let mut file = read_file_strict(&path)?;
    for (k, v) in pairs {
        file.credentials.insert(k.clone(), v.clone());
    }
    write_file(&path, &file)
}

/// Whether a custom provider has credentials available: either its key env
/// var is set, or an API key is stored in the config file.
pub fn custom_configured(provider: &CustomProvider) -> bool {
    let env_set = match provider.key_env.as_deref() {
        Some(var) => std::env::var_os(var).is_some(),
        None => false,
    };
    env_set || provider.api_key.is_some()
}

fn write_file(path: &PathBuf, file: &ProvidersFile) -> Result<PathBuf, String> {
    let mut out = String::from(
        "# inference-usage config (managed by `inference-usage add`)\n\
         # [credentials] holds API keys for built-in providers, keyed by env var name.\n\
         # [[provider]] entries are custom health-check-only providers (GET check_url with\n\
         # a Bearer key). If both key_env and api_key are set, the env var wins.\n\
         # This file can contain secrets — it is written with chmod 600.\n\n",
    );
    out.push_str(
        &toml::to_string_pretty(file).map_err(|e| format!("failed to serialize config: {e}"))?,
    );

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, out).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("cannot replace {}: {e}", path.display()))?;
    // The config may hold plaintext API keys: restrict it to the owner.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
            eprintln!(
                "warning: could not set 0600 permissions on {}: {e}",
                path.display()
            );
        }
    }
    Ok(path.clone())
}

impl CustomProvider {
    /// Health check: one authenticated GET. 2xx means the key works.
    pub async fn check(&self) -> ProviderResult {
        let p = self.label.as_str();
        let env_value = self
            .key_env
            .as_deref()
            .and_then(|v| providers::env_opt(&[v]));
        let Some((key, source)) =
            resolve_key(env_value, self.key_env.as_deref(), self.api_key.clone())
        else {
            let detail = match &self.key_env {
                Some(v) => {
                    format!("set {v} (or re-run `inference-usage add` to store the key) to enable")
                }
                None => "no API key configured — re-run `inference-usage add`".to_string(),
            };
            return vec![Row::note(p, "status", detail)];
        };
        match providers::http_status(&self.check_url, Some(&key), &[]).await {
            Ok(status) if (200..300).contains(&status) => vec![
                Row::ok(
                    p,
                    "api key",
                    "valid",
                    format!(
                        "authenticated against {} (key from {source})",
                        self.check_url
                    ),
                ),
                Row::note(
                    p,
                    "usage & credits",
                    "custom providers are health-check only (added via `inference-usage add`)",
                ),
            ],
            Ok(status @ (401 | 403)) => {
                vec![Row::err(
                    p,
                    format!("authentication rejected (HTTP {status})"),
                )]
            }
            Ok(status) => vec![Row::err(
                p,
                format!("unexpected HTTP {status} from {}", self.check_url),
            )],
            Err(e) => vec![Row::err(
                p,
                format!("request to {} failed: {e}", self.check_url),
            )],
        }
    }
}

/// Which key to use for the request: the environment variable wins over the
/// key stored in the config file. Returns the key and a human-readable source.
fn resolve_key(
    env_value: Option<String>,
    key_env: Option<&str>,
    stored: Option<String>,
) -> Option<(String, String)> {
    if let Some(k) = env_value {
        let source = key_env
            .map(|v| format!("${v}"))
            .unwrap_or_else(|| "env".into());
        return Some((k, source));
    }
    stored.map(|k| (k, "providers.toml".to_string()))
}

// ────────── list / remove / test support ──────────

/// One row of `inference-usage list`; also the JSON shape of `--json list`.
#[derive(Serialize)]
struct ListEntry {
    id: String,
    label: String,
    configured: bool,
}

/// `inference-usage list`: print every provider (built-ins first, then the
/// custom ones from the config) with its configuration status, then the
/// config file path. Returns the process exit code (always 0).
pub fn run_list(json: bool) -> i32 {
    let mut entries: Vec<ListEntry> = Vec::new();
    for id in BUILTIN_NAMES {
        entries.push(ListEntry {
            id: (*id).to_string(),
            label: builtin_label(id).to_string(),
            configured: builtin_configured(id),
        });
    }
    for provider in load() {
        entries.push(ListEntry {
            id: provider.name.clone(),
            label: provider.label.clone(),
            configured: custom_configured(&provider),
        });
    }

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&entries).expect("serialize list entries")
        );
        return 0;
    }

    let mut table = Table::new();
    table.set_header(vec!["Provider", "Description", "Status"]);
    for entry in &entries {
        let status = if entry.configured {
            "✓ configured"
        } else {
            "— not configured"
        };
        table.add_row(vec![
            Cell::new(&entry.id),
            Cell::new(&entry.label),
            Cell::new(status),
        ]);
    }
    println!("{table}");
    println!("config file: {}", config_path().display());
    0
}

/// Keys of the `[credentials]` table that belong to a built-in provider: the
/// entries `remove` deletes. Environment variables are never touched.
fn removable_credential_keys(
    credentials: &BTreeMap<String, String>,
    vars: &[&'static str],
) -> Vec<String> {
    vars.iter()
        .filter(|var| credentials.contains_key(**var))
        .map(|var| (*var).to_string())
        .collect()
}

/// `inference-usage remove <id>`: delete a custom provider entry, or — for a
/// built-in — delete only its stored `[credentials]` entries (environment
/// variables are never touched). Returns the process exit code.
pub fn run_remove(name: &str) -> i32 {
    let name = name.trim().to_lowercase();
    let path = config_path();
    let mut file = match read_file_strict(&path) {
        Ok(file) => file,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };

    if let Some(index) = file.providers.iter().position(|p| p.name == name) {
        let removed = file.providers.remove(index);
        match write_file(&path, &file) {
            Ok(path) => {
                println!(
                    "Removed custom provider `{}` (label `{}`) from {} ✓",
                    removed.name,
                    removed.label,
                    path.display()
                );
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        }
    } else {
        remove_builtin_credentials(&mut file, &name, &path)
    }
}

/// Delete the `[credentials]` entries stored for a built-in provider.
/// Exits non-zero when the id is unknown or nothing was stored.
fn remove_builtin_credentials(file: &mut ProvidersFile, name: &str, path: &PathBuf) -> i32 {
    let Some(vars) = builtin_credential_vars(name) else {
        eprintln!("error: `{name}` is not a custom provider or a built-in id");
        return 1;
    };
    let keys = removable_credential_keys(&file.credentials, vars);
    if keys.is_empty() {
        println!(
            "`{name}` has no stored credentials — it may rely on environment \
             variables, which cannot be removed from here"
        );
        return 1;
    }
    for key in &keys {
        file.credentials.remove(key);
    }
    match write_file(path, file) {
        Ok(path) => {
            println!(
                "Removed stored credential(s) for built-in `{name}` from {} ✓",
                path.display()
            );
            for key in &keys {
                println!("  {key}");
            }
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

// ────────── wizard ──────────

#[derive(Debug, Default)]
pub struct AddArgs {
    pub name: Option<String>,
    pub label: Option<String>,
    pub key_env: Option<String>,
    pub check_url: Option<String>,
    pub force: bool,
}

pub async fn run_add(args: AddArgs) -> i32 {
    let non_interactive = args.name.is_some()
        || args.label.is_some()
        || args.key_env.is_some()
        || args.check_url.is_some();

    let outcome = match collect(args, non_interactive) {
        Ok(o) => o,
        Err(msg) => {
            eprintln!("error: {msg}");
            return 1;
        }
    };

    match outcome {
        AddOutcome::Builtin { id, creds } => match save_credentials(&creds) {
            Ok(path) => {
                println!(
                    "\nSaved {} credential(s) for built-in `{id}` to {} (permissions 600) ✓",
                    creds.len(),
                    path.display()
                );
                println!("The built-in provider will use them as a fallback when the env vars are not set.");
                println!("\nCheck it with: inference-usage --only {id}");
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        AddOutcome::Custom(provider) => match save(&provider) {
            Ok(path) => builtin_save_report(&provider, &path),
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
    }
}

fn builtin_save_report(provider: &CustomProvider, path: &std::path::Path) -> i32 {
    {
        println!(
            "\nSaved custom provider `{}` to {}\n",
            provider.name,
            path.display()
        );
        match &provider.api_key {
            Some(_) => {
                println!("API key stored in the config file (permissions 600) ✓");
                if let Some(var) = &provider.key_env {
                    if std::env::var_os(var).is_some() {
                        println!(
                            "note: ${var} is also set and takes precedence over the stored key"
                        );
                    }
                }
            }
            None => {
                let var = provider.key_env.as_deref().unwrap_or("???");
                if std::env::var_os(var).is_some() {
                    println!("{var} is set in the environment ✓");
                } else {
                    println!(
                            "{var} is not set yet — add it to your environment or .env, e.g.:\n  {var}=sk-..."
                        );
                }
            }
        }
        println!("\nCheck it with: inference-usage --only {}", provider.name);
        0
    }
}

/// Interactive flow for a built-in provider: stores its credentials in the
/// config's [credentials] table instead of creating a custom entry.
fn builtin_credentials_flow(
    name: &str,
    input: &mut dyn FnMut(&str) -> Result<String, String>,
) -> Result<AddOutcome, String> {
    println!("`{name}` is a built-in provider — this stores its credentials in the config file (chmod 600) so you don't need env vars.\n");
    let Some(vars) = builtin_credential_vars(name) else {
        return Err(format!("`{name}` is not a built-in provider"));
    };
    let mut creds = Vec::new();
    for var in vars {
        match read_secret(&format!("{var} (hidden input, empty to skip): "), input)? {
            Some(v) => creds.push(((*var).to_string(), v)),
            None => println!("  skipped {var}"),
        }
    }
    if creds.is_empty() {
        return Err("no credentials entered — nothing stored".to_string());
    }
    println!(
        "\nAbout to save {} credential(s) for `{name}`:",
        creds.len()
    );
    for (k, _) in &creds {
        println!("  {k}");
    }
    let confirm = input("Save? [Y/n] ")?;
    if !confirm.is_empty()
        && !confirm.eq_ignore_ascii_case("y")
        && !confirm.eq_ignore_ascii_case("yes")
    {
        return Err("aborted".to_string());
    }
    Ok(AddOutcome::Builtin {
        id: name.to_string(),
        creds,
    })
}

fn collect(args: AddArgs, non_interactive: bool) -> Result<AddOutcome, String> {
    if non_interactive {
        let name = args
            .name
            .ok_or("--name is required in non-interactive mode")?;
        let key_env = args
            .key_env
            .ok_or("--key-env is required in non-interactive mode")?;
        let check_url = args
            .check_url
            .ok_or("--check-url is required in non-interactive mode")?;
        let name = normalize_name(&name)?;
        if builtin_credential_vars(&name).is_some() {
            return Err(format!(
                "`{name}` is a built-in provider — run `inference-usage add` interactively to store its credentials, or set the corresponding env var"
            ));
        }
        let key_env = normalize_env_var(&key_env)?;
        let check_url = validate_url(&check_url)?;
        let label = args
            .label
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty());
        let label = label.unwrap_or_else(|| default_label(&name));
        check_collisions(&name, args.force)?;
        return Ok(AddOutcome::Custom(CustomProvider {
            name,
            label,
            key_env: Some(key_env),
            api_key: None,
            check_url,
        }));
    }

    println!("== Add a provider ==\n");

    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let mut input = |prompt: &str| -> Result<String, String> {
        print!("{prompt}");
        std::io::stdout().flush().map_err(|e| e.to_string())?;
        match lines.next() {
            Some(Ok(line)) => Ok(line.trim().to_string()),
            Some(Err(e)) => Err(format!("failed to read input: {e}")),
            None => Err("unexpected end of input".to_string()),
        }
    };

    match choose_provider(&mut input)? {
        ProviderChoice::Builtin(id) => return builtin_credentials_flow(id, &mut input),
        ProviderChoice::Custom => {}
    }

    let name = loop {
        let raw = input("Provider id (e.g. groq): ")?;
        match normalize_name(&raw) {
            Ok(n) => break n,
            Err(e) => println!("  ! {e}"),
        }
    };

    if load().iter().any(|p| p.name == name) {
        let answer = input(&format!(
            "`{name}` already exists in the config. Overwrite? [y/N] "
        ))?;
        if !answer.eq_ignore_ascii_case("y") && !answer.eq_ignore_ascii_case("yes") {
            return Err("aborted".to_string());
        }
    }

    let default_label = default_label(&name);
    let label_raw = input(&format!("Display name [{default_label}]: "))?;
    let label = if label_raw.is_empty() {
        default_label
    } else {
        label_raw
    };

    let prompt_env_var = |input: &mut dyn FnMut(&str) -> Result<String, String>| {
        Ok::<String, String>(loop {
            let raw = input("Env var holding the API key (e.g. GROQ_API_KEY) — or just press Enter to set one up later: ")?;
            if raw.trim().is_empty() {
                // defer: no key yet; user can set the env var later
                break String::new();
            }
            match normalize_env_var(&raw) {
                Ok(v) => break v,
                Err(e) => println!("  ! {e}"),
            }
        })
    };

    let api_key = read_secret(
        "API key (input hidden; leave empty to use an env var): ",
        &mut input,
    )?;
    let key_env = if api_key.is_none() {
        let v = prompt_env_var(&mut input)?;
        if v.is_empty() {
            None
        } else {
            Some(v)
        }
    } else {
        None
    };

    let check_url = loop {
        let raw =
            input("Endpoint to GET with bearer auth (e.g. https://api.example.com/v1/models): ")?;
        match validate_url(&raw) {
            Ok(u) => break u,
            Err(e) => println!("  ! {e}"),
        }
    };

    println!("\nAbout to save:");
    println!("  name:      {name}");
    println!("  label:     {label}");
    match (&key_env, &api_key) {
        (Some(v), _) => println!("  key:       from env var ${v}"),
        (None, Some(_)) => println!("  key:       stored in providers.toml (chmod 600)"),
        (None, None) => println!("  key:       none yet (set later via env var)"),
    }
    println!("  check_url: {check_url}");
    let confirm = input("Save? [Y/n] ")?;
    if !confirm.is_empty()
        && !confirm.eq_ignore_ascii_case("y")
        && !confirm.eq_ignore_ascii_case("yes")
    {
        return Err("aborted".to_string());
    }

    Ok(AddOutcome::Custom(CustomProvider {
        name,
        label,
        key_env,
        api_key,
        check_url,
    }))
}

enum ProviderChoice {
    Builtin(&'static str),
    Custom,
}

const CUSTOM_LABEL: &str = "Custom provider (any other API)";

fn builtin_label(id: &str) -> &'static str {
    match id {
        "openrouter" => "OpenRouter — credits, key limits, usage",
        "ollama" => "Ollama Cloud — balance and 30-day usage",
        "opencode-go" => "OpenCode Go — subscription window usage",
        "opencode-zen" => "OpenCode Zen — prepaid balance",
        "cerebras" => "Cerebras — key check only (no usage API)",
        "deepseek" => "DeepSeek — prepaid balance",
        _ => "built-in provider",
    }
}

pub fn builtin_configured(id: &str) -> bool {
    builtin_credential_vars(id)
        .map(|vars| {
            vars.iter().any(|v| std::env::var_os(v).is_some()) || stored_credential(vars).is_some()
        })
        .unwrap_or(false)
}

fn configured_marker(id: &str) -> &'static str {
    if builtin_configured(id) {
        "  ✓ configured"
    } else {
        ""
    }
}

/// Show the provider picker: arrow-key select on a terminal, numbered list
/// on piped stdin.
fn choose_provider(
    input: &mut dyn FnMut(&str) -> Result<String, String>,
) -> Result<ProviderChoice, String> {
    let labels: Vec<String> = BUILTIN_NAMES
        .iter()
        .map(|id| format!("{}{}", builtin_label(id), configured_marker(id)))
        .chain(std::iter::once(CUSTOM_LABEL.to_string()))
        .collect();

    let index = if std::io::stdin().is_terminal() {
        dialoguer::Select::new()
            .with_prompt("Which provider do you want to add?")
            .items(&labels)
            .default(0)
            .interact_opt()
            .map_err(|e| format!("selection failed: {e}"))?
            .ok_or_else(|| "aborted".to_string())?
    } else {
        for (i, label) in labels.iter().enumerate() {
            println!("  {}) {}", i + 1, label);
        }
        let raw = input("Choose a number or provider id: ")?
            .trim()
            .to_lowercase();
        match raw.parse::<usize>() {
            Ok(n) if n >= 1 && n <= labels.len() => n - 1,
            _ => {
                if let Some(id) = BUILTIN_NAMES.iter().find(|id| ***id == raw) {
                    return Ok(ProviderChoice::Builtin(id));
                }
                if raw == "custom" || raw == "other" {
                    return Ok(ProviderChoice::Custom);
                }
                return Err(format!("unrecognized choice `{raw}`"));
            }
        }
    };

    if index < BUILTIN_NAMES.len() {
        Ok(ProviderChoice::Builtin(BUILTIN_NAMES[index]))
    } else {
        Ok(ProviderChoice::Custom)
    }
}

/// Read a secret: hidden input on a terminal (rpassword), a plain line otherwise.
fn read_secret(
    prompt: &str,
    input: &mut dyn FnMut(&str) -> Result<String, String>,
) -> Result<Option<String>, String> {
    if std::io::stdin().is_terminal() {
        let secret = rpassword::prompt_password(prompt)
            .map_err(|e| format!("failed to read input: {e}"))?
            .trim()
            .to_string();
        Ok(if secret.is_empty() {
            None
        } else {
            Some(secret)
        })
    } else {
        let raw = input(prompt)?;
        let raw = raw.trim().to_string();
        Ok(if raw.is_empty() { None } else { Some(raw) })
    }
}

fn default_label(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => name.to_string(),
    }
}

fn normalize_name(raw: &str) -> Result<String, String> {
    let name = raw.trim().to_lowercase();
    if name.is_empty() {
        return Err("name cannot be empty".into());
    }
    if name.len() > 32 {
        return Err("name must be at most 32 characters".into());
    }
    let Some(first) = name.chars().next() else {
        return Err("name cannot be empty".into());
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err("name must start with a lowercase letter or digit".into());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err("name may only contain lowercase letters, digits and dashes".into());
    }
    if BUILTIN_NAMES.contains(&name.as_str()) {
        // built-in ids are valid input: the wizard offers to store their credentials
        return Ok(name);
    }
    Ok(name)
}

fn normalize_env_var(raw: &str) -> Result<String, String> {
    let var = raw.trim().to_uppercase();
    let mut chars = var.chars();
    match chars.next() {
        Some(c) if c.is_ascii_uppercase() || c == '_' => {}
        _ => return Err("env var name must start with a letter or underscore".into()),
    }
    if !var
        .chars()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        return Err("env var name may only contain A-Z, 0-9 and _".into());
    }
    Ok(var)
}

fn validate_url(raw: &str) -> Result<String, String> {
    let url = raw.trim().to_string();
    if url.starts_with("https://") {
        return Ok(url);
    }
    if url.starts_with("http://") {
        eprintln!("  warning: http:// is not encrypted; prefer https://");
        return Ok(url);
    }
    Err("URL must start with https:// (or http:// for local testing)".into())
}

fn check_collisions(name: &str, force: bool) -> Result<(), String> {
    if force {
        return Ok(());
    }
    if load().iter().any(|p| p.name == name) {
        return Err(format!(
            "`{name}` already exists in the config (use --force to overwrite)"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_validation() {
        assert_eq!(normalize_name("Groq").unwrap(), "groq");
        assert_eq!(normalize_name("  my-provider2 ").unwrap(), "my-provider2");
        assert!(normalize_name("").is_err());
        assert!(normalize_name("-bad").is_err());
        assert!(normalize_name("has space").is_err());
        assert!(normalize_name("under_score").is_err());
        assert!(normalize_name("cerebras").is_ok()); // built-ins are handled by the wizard
    }

    #[test]
    fn env_var_validation() {
        assert_eq!(normalize_env_var("groq_api_key").unwrap(), "GROQ_API_KEY");
        assert!(normalize_env_var("1BAD").is_err());
        assert!(normalize_env_var("HAS-DASH").is_err());
    }

    #[test]
    fn url_validation() {
        assert!(validate_url("https://api.groq.com/openai/v1/models").is_ok());
        assert!(validate_url("http://localhost:8080/v1/models").is_ok());
        assert!(validate_url("api.groq.com").is_err());
        assert!(validate_url("ftp://x").is_err());
    }

    #[test]
    fn config_roundtrip() {
        let provider = CustomProvider {
            name: "groq".into(),
            label: "Groq".into(),
            key_env: Some("GROQ_API_KEY".into()),
            api_key: None,
            check_url: "https://api.groq.com/openai/v1/models".into(),
        };
        let file = ProvidersFile {
            credentials: Default::default(),
            providers: vec![provider.clone()],
        };
        let serialized = toml::to_string_pretty(&file).unwrap();
        assert!(
            !serialized.contains("api_key"),
            "absent key must not be serialized"
        );
        let parsed: ProvidersFile = toml::from_str(&serialized).unwrap();
        assert_eq!(parsed.providers, vec![provider]);
    }

    #[test]
    fn config_roundtrip_with_stored_key() {
        let provider = CustomProvider {
            name: "openrouter".into(),
            label: "OpenRouter".into(),
            key_env: None,
            api_key: Some("sk-or-test-123".into()),
            check_url: "https://openrouter.ai/api/v1/auth/key".into(),
        };
        let file = ProvidersFile {
            credentials: Default::default(),
            providers: vec![provider.clone()],
        };
        let serialized = toml::to_string_pretty(&file).unwrap();
        let parsed: ProvidersFile = toml::from_str(&serialized).unwrap();
        assert_eq!(parsed.providers, vec![provider]);
    }

    #[test]
    fn config_without_key_fields_still_parses() {
        // Entries written by earlier versions had only key_env and no api_key.
        let legacy = "[[provider]]\nname = \"groq\"\nlabel = \"Groq\"\nkey_env = \"GROQ_API_KEY\"\ncheck_url = \"https://api.groq.com/openai/v1/models\"\n";
        let parsed: ProvidersFile = toml::from_str(legacy).unwrap();
        assert_eq!(parsed.providers[0].key_env.as_deref(), Some("GROQ_API_KEY"));
        assert_eq!(parsed.providers[0].api_key, None);
    }

    #[test]
    fn credentials_roundtrip() {
        let toml_str = "[credentials]\nOPENROUTER_API_KEY = \"sk-or-test\"\n\n[[provider]]\nname = \"groq\"\nlabel = \"Groq\"\nkey_env = \"GROQ_API_KEY\"\ncheck_url = \"https://api.groq.com/openai/v1/models\"\n";
        let parsed: ProvidersFile = toml::from_str(toml_str).unwrap();
        assert_eq!(
            parsed
                .credentials
                .get("OPENROUTER_API_KEY")
                .map(String::as_str),
            Some("sk-or-test")
        );
        assert_eq!(parsed.providers.len(), 1);
        let serialized = toml::to_string_pretty(&parsed).unwrap();
        let reparsed: ProvidersFile = toml::from_str(&serialized).unwrap();
        assert_eq!(reparsed.credentials, parsed.credentials);
        assert_eq!(reparsed.providers, parsed.providers);
    }

    #[test]
    fn stored_credential_lookup() {
        let dir =
            std::env::temp_dir().join(format!("inference-usage-cred-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("providers.toml");
        fs::write(
            &path,
            "[credentials]\nOPENROUTER_API_KEY = \"sk-stored\"\nOPENCODE_API_KEY = \"oc-stored\"\n",
        )
        .unwrap();
        assert_eq!(
            stored_credential_in(&path, &["OPENROUTER_API_KEY"]).as_deref(),
            Some("sk-stored")
        );
        // order of names respected
        assert_eq!(
            stored_credential_in(&path, &["NOPE", "OPENCODE_API_KEY"]).as_deref(),
            Some("oc-stored")
        );
        // missing file / missing key
        assert_eq!(
            stored_credential_in(&dir.join("missing.toml"), &["X"]),
            None
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn builtin_credential_vars_mapping() {
        assert_eq!(
            builtin_credential_vars("openrouter"),
            Some(&["OPENROUTER_API_KEY", "OPENROUTER_MANAGEMENT_KEY"][..])
        );
        assert_eq!(
            builtin_credential_vars("opencode-zen"),
            Some(
                &[
                    "OPENCODE_ZEN_API_KEY",
                    "OPENCODE_API_KEY",
                    "OPENCODE_CONSOLE_COOKIE",
                    "OPENCODE_WORKSPACE_ID"
                ][..]
            )
        );
        assert_eq!(
            builtin_credential_vars("deepseek"),
            Some(&["DEEPSEEK_API_KEY"][..])
        );
        assert_eq!(builtin_credential_vars("groq"), None);
    }

    #[test]
    fn removable_credential_keys_only_matches_stored_builtin_vars() {
        let mut credentials = BTreeMap::new();
        credentials.insert("OPENROUTER_API_KEY".to_string(), "sk-or".into());
        credentials.insert("OPENROUTER_MANAGEMENT_KEY".to_string(), "sk-or-mgmt".into());
        credentials.insert("CEREBRAS_API_KEY".to_string(), "csk".into());
        // Only the openrouter vars that are actually stored are removable.
        assert_eq!(
            removable_credential_keys(&credentials, builtin_credential_vars("openrouter").unwrap()),
            vec![
                "OPENROUTER_API_KEY".to_string(),
                "OPENROUTER_MANAGEMENT_KEY".to_string()
            ]
        );
        // A built-in whose vars are not stored yields nothing to remove.
        assert!(removable_credential_keys(
            &credentials,
            builtin_credential_vars("deepseek").unwrap()
        )
        .is_empty());
        assert!(removable_credential_keys(&credentials, &["NOT_STORED"]).is_empty());
    }

    #[test]
    fn custom_configured_without_key_env() {
        // With key_env unset the check is deterministic (no env lookup):
        // a stored api_key counts as configured, nothing counts as not.
        let base = || CustomProvider {
            name: "groq".into(),
            label: "Groq".into(),
            key_env: None,
            api_key: None,
            check_url: "https://api.groq.com/openai/v1/models".into(),
        };
        let mut stored = base();
        stored.api_key = Some("gsk-test".into());
        assert!(custom_configured(&stored));
        assert!(!custom_configured(&base()));
    }

    #[test]
    fn resolve_key_precedence() {
        let stored = Some("stored-key".to_string());
        // env wins over stored key
        let (k, src) = resolve_key(Some("env-key".into()), Some("MY_VAR"), stored.clone()).unwrap();
        assert_eq!(k, "env-key");
        assert_eq!(src, "$MY_VAR");
        // stored key used when env is missing
        let (k, src) = resolve_key(None, Some("MY_VAR"), stored).unwrap();
        assert_eq!(k, "stored-key");
        assert_eq!(src, "providers.toml");
        // nothing configured
        assert!(resolve_key(None, Some("MY_VAR"), None).is_none());
        assert!(resolve_key(None, None, None).is_none());
    }
}
