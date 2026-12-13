mod custom;
mod providers;

use std::future::Future;
use std::io::IsTerminal;
use std::pin::Pin;

use clap::{Parser, Subcommand};
use comfy_table::{Cell, Color, Table};
use indicatif::ProgressBar;

/// Check inference consumption and limits across providers.
///
/// Reads credentials from the environment (a `.env` file in the current
/// directory is loaded automatically). See README.md for the variable names.
#[derive(Parser)]
#[command(name = "inference-usage", version, about)]
struct Cli {
    /// Emit JSON instead of a table
    #[arg(long)]
    json: bool,

    /// Only check the given providers (comma-separated; built-ins:
    /// openrouter,ollama,opencode-go,opencode-zen,cerebras,deepseek, plus any custom
    /// providers added with `inference-usage add`)
    #[arg(long, value_delimiter = ',')]
    only: Vec<String>,

    /// Sum the prepaid USD balances and print a total line after the table
    #[arg(long)]
    total: bool,

    /// Also show the "set X to enable" hint rows for unconfigured providers
    #[arg(long)]
    all: bool,

    /// Print plain output without ANSI colors
    #[arg(long)]
    no_color: bool,

    /// Exit with code 2 if any usage window is at or above this percent (e.g. --warn 80)
    #[arg(long, value_name = "PCT")]
    warn: Option<f64>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Add a new provider interactively (saved to the user config; health-check only)
    Add {
        /// Provider id, e.g. `groq` (non-interactive mode; requires --key-env and --check-url)
        #[arg(long)]
        name: Option<String>,

        /// Display name for the report (defaults to the provider id)
        #[arg(long)]
        label: Option<String>,

        /// Environment variable that holds the API key, e.g. GROQ_API_KEY
        #[arg(long)]
        key_env: Option<String>,

        /// URL to GET with bearer auth to verify the key, e.g. https://api.groq.com/openai/v1/models
        #[arg(long)]
        check_url: Option<String>,

        /// Overwrite an existing custom provider with the same name
        #[arg(long)]
        force: bool,
    },

    /// List all providers (built-ins and custom) and whether they are configured
    List,

    /// Remove a custom provider, or a built-in's stored credentials
    Remove {
        /// Provider id (custom provider name or built-in id), case-insensitive
        name: String,
    },

    /// Run a single provider and print its rows
    Test {
        /// Provider id (custom provider name or built-in id), case-insensitive
        name: String,
    },
}

type ProviderFuture = Pin<Box<dyn Future<Output = providers::ProviderResult> + Send>>;

#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();
    let cli = Cli::parse();

    // Built before the match: `cli.command` is moved into the scrutinee, so
    // the Test arm cannot borrow `cli` afterwards.
    let test_style = ReportStyle::for_test(&cli);

    match cli.command {
        Some(Command::Add {
            name,
            label,
            key_env,
            check_url,
            force,
        }) => {
            let code = custom::run_add(custom::AddArgs {
                name,
                label,
                key_env,
                check_url,
                force,
            })
            .await;
            std::process::exit(code);
        }
        Some(Command::List) => std::process::exit(custom::run_list(cli.json)),
        Some(Command::Remove { name }) => std::process::exit(custom::run_remove(&name)),
        Some(Command::Test { name }) => {
            let code = run_test(test_style, name).await;
            std::process::exit(code);
        }
        None => run_report(cli).await,
    }
}

/// Every provider this binary can run: the built-ins first, then the custom
/// providers from the user config.
fn all_providers() -> Vec<(String, ProviderFuture)> {
    let mut all: Vec<(String, ProviderFuture)> = vec![
        ("openrouter".into(), Box::pin(providers::openrouter())),
        ("ollama".into(), Box::pin(providers::ollama_cloud())),
        ("opencode-go".into(), Box::pin(providers::opencode_go())),
        ("opencode-zen".into(), Box::pin(providers::opencode_zen())),
        ("cerebras".into(), Box::pin(providers::cerebras())),
        ("deepseek".into(), Box::pin(providers::deepseek())),
    ];
    for custom_provider in custom::load() {
        let id = custom_provider.name.clone();
        all.push((id, Box::pin(async move { custom_provider.check().await })));
    }
    all
}

/// How a report is rendered: shared by the default report and `test <id>`.
struct ReportStyle {
    json: bool,
    /// Show the "set X to enable" hint rows; `test <id>` always shows them
    /// because the provider was explicitly requested.
    show_hints: bool,
    total: bool,
    color: bool,
    /// Exit-code-2 threshold from `--warn` (percent used).
    warn: Option<f64>,
}

impl ReportStyle {
    fn from_cli(cli: &Cli) -> Self {
        Self {
            json: cli.json,
            show_hints: cli.all,
            total: cli.total,
            color: colors_enabled(cli),
            warn: cli.warn,
        }
    }

    fn for_test(cli: &Cli) -> Self {
        Self {
            show_hints: true,
            ..Self::from_cli(cli)
        }
    }
}

/// Fetch the selected providers concurrently, keep their order, render the
/// rows (JSON or table) and return the exit code: 1 if any row is an error,
/// 2 if a `--warn` threshold was exceeded, 0 otherwise.
async fn fetch_and_render(style: &ReportStyle, selected: Vec<(String, ProviderFuture)>) -> i32 {
    let mut set = tokio::task::JoinSet::new();
    for (idx, (_, f)) in selected.into_iter().enumerate() {
        set.spawn(async move { (idx, f.await) });
    }

    // Spinner only makes sense for table output on a terminal; the JSON path
    // must not print anything but the JSON array.
    let spinner = (!style.json && std::io::stdout().is_terminal()).then(|| {
        let pb = ProgressBar::new_spinner();
        pb.set_message("querying providers…");
        pb.enable_steady_tick(std::time::Duration::from_millis(100));
        pb
    });

    let mut ordered: Vec<Option<providers::ProviderResult>> = vec![None; set.len()];
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok((idx, rows)) => ordered[idx] = Some(rows),
            Err(e) => eprintln!("warning: provider task failed: {e}"),
        }
    }
    if let Some(pb) = spinner {
        pb.finish_and_clear();
    }
    let rows: Vec<providers::Row> = ordered.into_iter().flatten().flatten().collect();

    // Threshold monitor (--warn): warnings go to stderr so that --json
    // output on stdout stays machine-readable. Applies in both modes.
    let mut threshold_exceeded = false;
    if let Some(threshold) = style.warn {
        for row in &rows {
            if let Some(pct) = row.percent {
                if pct >= threshold {
                    eprintln!(
                        "warning: {} {} at {pct:.1}% used (threshold {threshold}%)",
                        row.provider, row.metric
                    );
                    threshold_exceeded = true;
                }
            }
        }
    }

    if style.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&rows).expect("serialize rows")
        );
    } else {
        let color = style.color;
        let mut table = Table::new();
        table.set_header(vec!["Provider", "Metric", "Value", "Detail"]);
        for row in &rows {
            if !style.show_hints && is_unconfigured_hint(row) {
                continue;
            }
            table.add_row(vec![
                Cell::new(&row.provider),
                Cell::new(&row.metric),
                value_cell(row, color),
                Cell::new(&row.detail),
            ]);
        }
        println!("{table}");

        if style.total {
            print_usd_total(&rows);
        }
    }

    let has_error = rows.iter().any(|r| r.metric == "error");
    if has_error {
        1
    } else if threshold_exceeded {
        2
    } else {
        0
    }
}

async fn run_report(cli: Cli) {
    let selected: Vec<_> = all_providers()
        .into_iter()
        .filter(|(name, _)| {
            cli.only.is_empty() || cli.only.iter().any(|o| o.eq_ignore_ascii_case(name))
        })
        .collect();
    let style = ReportStyle::from_cli(&cli);
    let code = fetch_and_render(&style, selected).await;
    if code != 0 {
        std::process::exit(code);
    }
}

/// `inference-usage test <id>`: run only the named provider and print its
/// rows like the default report. Returns the process exit code.
async fn run_test(style: ReportStyle, name: String) -> i32 {
    let selected: Vec<_> = all_providers()
        .into_iter()
        .filter(|(id, _)| id.eq_ignore_ascii_case(&name))
        .collect();
    if selected.is_empty() {
        let mut ids: Vec<String> = custom::BUILTIN_NAMES
            .iter()
            .map(|id| (*id).to_string())
            .collect();
        ids.extend(custom::load().into_iter().map(|p| p.name));
        eprintln!("error: no provider named `{name}`");
        eprintln!("valid provider ids: {}", ids.join(", "));
        return 1;
    }
    // A provider the user asked for explicitly always shows its hint rows.
    fetch_and_render(&style, selected).await
}

/// Value cell of a row: red for errors, yellow for note rows, plain otherwise
/// (and always plain when colors are disabled).
fn value_cell(row: &providers::Row, color: bool) -> Cell {
    if !color {
        Cell::new(&row.value)
    } else if row.metric == "error" {
        Cell::new(&row.value).fg(Color::Red)
    } else if row.metric == "status" || row.value == "n/a" {
        Cell::new(&row.value).fg(Color::Yellow)
    } else {
        Cell::new(&row.value)
    }
}

/// Print the `--total` summary line over the rows carrying a USD balance.
fn print_usd_total(rows: &[providers::Row]) {
    let usd_rows: Vec<f64> = rows.iter().filter_map(|r| r.usd).collect();
    if usd_rows.is_empty() {
        println!("no USD balances to total");
    } else {
        let sum: f64 = usd_rows.iter().sum();
        println!(
            "Total balance: ${sum:.2} across {} provider(s)",
            usd_rows.len()
        );
    }
}

/// Whether to colorize table cells: --no-color wins, then the NO_COLOR
/// environment variable (any non-empty value), then terminal detection.
fn colors_enabled(cli: &Cli) -> bool {
    if cli.no_color {
        return false;
    }
    if std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
        return false;
    }
    std::io::stdout().is_terminal()
}

/// The "set X to enable" note rows shown for providers without credentials.
/// Other note rows (e.g. OpenRouter's "requires a management key" row or
/// OpenCode Go's "no Go subscription" note) must stay visible.
fn is_unconfigured_hint(row: &providers::Row) -> bool {
    row.metric == "status" && row.detail.starts_with("set ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_set_prefixed_status_rows_are_unconfigured_hints() {
        assert!(is_unconfigured_hint(&providers::Row::note(
            "OpenRouter",
            "status",
            "set OPENROUTER_API_KEY (and optionally OPENROUTER_MANAGEMENT_KEY) to enable"
        )));
        // Other status rows and non-status notes stay visible.
        assert!(!is_unconfigured_hint(&providers::Row::note(
            "OpenCode Go",
            "status",
            "key has no Go subscription (or it expired) — see opencode.ai/console"
        )));
        assert!(!is_unconfigured_hint(&providers::Row::note(
            "OpenRouter",
            "credits",
            "requires a management key (set OPENROUTER_MANAGEMENT_KEY); skipping"
        )));
        assert!(!is_unconfigured_hint(&providers::Row::ok(
            "P",
            "balance",
            "$1.00",
            "set something in stone"
        )));
        assert!(!is_unconfigured_hint(&providers::Row::err("P", "boom")));
    }
}

#[cfg(test)]
mod warn_tests {
    use super::*;

    /// A style with all fields explicit; `warn` is the threshold under test.
    fn style(warn: Option<f64>) -> ReportStyle {
        ReportStyle {
            json: true,
            show_hints: true,
            total: false,
            color: false,
            warn,
        }
    }

    /// A stub provider returning fixed rows; the future completes instantly.
    fn stub(name: &str, rows: providers::ProviderResult) -> (String, ProviderFuture) {
        (name.to_string(), Box::pin(async { rows }))
    }

    #[tokio::test]
    async fn percent_at_or_above_threshold_exits_2() {
        let selected = vec![stub(
            "fake",
            vec![providers::Row::ok("Fake", "key limit", "$0.00", "").with_percent(99.0)],
        )];
        let code = fetch_and_render(&style(Some(80.0)), selected).await;
        assert_eq!(code, 2);
    }

    #[tokio::test]
    async fn error_row_beats_threshold() {
        let selected = vec![stub(
            "fake",
            vec![
                providers::Row::err("Fake", "boom"),
                providers::Row::ok("Fake", "window", "99% used", "").with_percent(99.0),
            ],
        )];
        let code = fetch_and_render(&style(Some(80.0)), selected).await;
        assert_eq!(code, 1);
    }

    #[tokio::test]
    async fn percent_below_threshold_exits_0() {
        let selected = vec![stub(
            "fake",
            vec![providers::Row::ok("Fake", "window", "42% used", "").with_percent(42.0)],
        )];
        let code = fetch_and_render(&style(Some(80.0)), selected).await;
        assert_eq!(code, 0);
    }
}
