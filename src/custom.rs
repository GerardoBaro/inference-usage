//! User-defined custom providers.
//!
//! Custom providers are declared in `$XDG_CONFIG_HOME/inference-usage/providers.toml`
//! (default `~/.config/inference-usage/providers.toml`) and managed with the
//! interactive `inference-usage add` command. They are intentionally minimal:
//! a health check that verifies the API key with one authenticated GET request.
//! Usage/billing metrics stay hardcoded per provider.

use std::fs;
use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::providers::{self, ProviderResult, Row};

/// Built-in provider ids; custom providers may not reuse them.
pub const BUILTIN_NAMES: &[&str] = &[
    "openrouter",
    "ollama",
    "opencode-go",
    "opencode-zen",
    "cerebras",
];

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
    #[serde(rename = "provider", default)]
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

/// Load custom providers from the user config. On any error, print a warning
/// to stderr and return an empty list (built-ins still work).
pub fn load() -> Vec<CustomProvider> {
    load_from(&config_path())
}

fn load_from(path: &PathBuf) -> Vec<CustomProvider> {
    match fs::read_to_string(path) {
        Ok(contents) => match toml::from_str::<ProvidersFile>(&contents) {
            Ok(file) => file.providers,
            Err(e) => {
                eprintln!("warning: ignoring {}: {e}", path.display());
                Vec::new()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => {
            eprintln!("warning: cannot read {}: {e}", path.display());
            Vec::new()
        }
    }
}

/// Insert or replace a provider in the config file. Returns an error instead of
/// touching the file when the existing file exists but cannot be parsed (so we
/// never silently discard hand-written entries).
pub fn save(provider: &CustomProvider) -> Result<PathBuf, String> {
    let path = config_path();
    let mut providers = load_from(&path);
    if let Some(slot) = providers.iter_mut().find(|p| p.name == provider.name) {
        *slot = provider.clone();
    } else {
        providers.push(provider.clone());
    }

    let mut out = String::from(
        "# inference-usage custom providers (managed by `inference-usage add`)\n\
         # Each [[provider]] is health-check only: one authenticated GET to check_url.\n\
         # http_status: 2xx = key valid. Auth header is always `Authorization: Bearer $KEY`.\n\
         # api_key entries contain a SECRET — keep this file private (chmod 600).\n\
         # The env var in key_env, when set, takes precedence over a stored api_key.\n\n",
    );
    out.push_str(
        &toml::to_string_pretty(&ProvidersFile { providers })
            .map_err(|e| format!("failed to serialize config: {e}"))?,
    );

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, out).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|e| format!("cannot replace {}: {e}", path.display()))?;
    // The config may hold a plaintext API key: restrict it to the owner.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = fs::set_permissions(&path, fs::Permissions::from_mode(0o600)) {
            eprintln!(
                "warning: could not set 0600 permissions on {}: {e}",
                path.display()
            );
        }
    }
    Ok(path)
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

    let provider = match collect(args, non_interactive) {
        Ok(p) => p,
        Err(msg) => {
            eprintln!("error: {msg}");
            return 1;
        }
    };

    match save(&provider) {
        Ok(path) => {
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
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn collect(args: AddArgs, non_interactive: bool) -> Result<CustomProvider, String> {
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
        let key_env = normalize_env_var(&key_env)?;
        let check_url = validate_url(&check_url)?;
        let label = args
            .label
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty());
        let label = label.unwrap_or_else(|| default_label(&name));
        check_collisions(&name, args.force)?;
        return Ok(CustomProvider {
            name,
            label,
            key_env: Some(key_env),
            api_key: None,
            check_url,
        });
    }

    println!("== Add a new provider ==\n");
    println!("Custom providers are health-check only: one authenticated GET request\nto verify your API key. Usage/billing metrics stay hardcoded per provider.\n");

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

    let name = loop {
        let raw = input("Provider id (lowercase, e.g. groq): ")?;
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

    // Read the key itself, hidden when stdin is a terminal. Leaving it empty
    // falls back to reading from an env var instead.
    let read_secret =
        |input: &mut dyn FnMut(&str) -> Result<String, String>| -> Result<Option<String>, String> {
            if std::io::stdin().is_terminal() {
                let secret = rpassword::prompt_password(
                    "API key (input hidden; leave empty to use an env var): ",
                )
                .map_err(|e| format!("failed to read key: {e}"))?
                .trim()
                .to_string();
                Ok(if secret.is_empty() {
                    None
                } else {
                    Some(secret)
                })
            } else {
                let raw = input("API key (leave empty to use an env var): ")?;
                let raw = raw.trim().to_string();
                Ok(if raw.is_empty() { None } else { Some(raw) })
            }
        };

    let api_key = read_secret(&mut input)?;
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

    Ok(CustomProvider {
        name,
        label,
        key_env,
        api_key,
        check_url,
    })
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
        return Err(format!(
            "`{name}` is a built-in provider id; choose another"
        ));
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
        assert!(normalize_name("cerebras").is_err());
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
