mod custom;
mod providers;

use std::future::Future;
use std::pin::Pin;

use clap::{Parser, Subcommand};
use comfy_table::{Cell, Color, Table};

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
}

type ProviderFuture = Pin<Box<dyn Future<Output = providers::ProviderResult> + Send>>;

#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();
    let cli = Cli::parse();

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
        None => run_report(cli).await,
    }
}

async fn run_report(cli: Cli) {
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

    let selected: Vec<_> = all
        .into_iter()
        .filter(|(name, _)| {
            cli.only.is_empty() || cli.only.iter().any(|o| o.eq_ignore_ascii_case(name))
        })
        .collect();

    let mut set = tokio::task::JoinSet::new();
    for (idx, (_, f)) in selected.into_iter().enumerate() {
        set.spawn(async move { (idx, f.await) });
    }
    let mut ordered: Vec<Option<providers::ProviderResult>> = vec![None; set.len()];
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok((idx, rows)) => ordered[idx] = Some(rows),
            Err(e) => eprintln!("warning: provider task failed: {e}"),
        }
    }
    let rows: Vec<providers::Row> = ordered.into_iter().flatten().flatten().collect();

    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&rows).expect("serialize rows")
        );
        return;
    }

    let mut table = Table::new();
    table.set_header(vec!["Provider", "Metric", "Value", "Detail"]);
    for row in &rows {
        let value_cell = if row.metric == "error" {
            Cell::new(&row.value).fg(Color::Red)
        } else {
            Cell::new(&row.value)
        };
        table.add_row(vec![
            Cell::new(&row.provider),
            Cell::new(&row.metric),
            value_cell,
            Cell::new(&row.detail),
        ]);
    }
    println!("{table}");

    if rows.iter().any(|r| r.metric == "error") {
        std::process::exit(1);
    }
}
