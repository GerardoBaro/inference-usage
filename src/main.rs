mod providers;

use clap::Parser;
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

    /// Only check the given providers (comma-separated: openrouter,ollama,opencode-go,opencode-zen,cerebras)
    #[arg(long, value_delimiter = ',')]
    only: Vec<String>,
}

#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();
    let cli = Cli::parse();

    let all: Vec<(
        &str,
        fn() -> std::pin::Pin<
            Box<dyn std::future::Future<Output = providers::ProviderResult> + Send>,
        >,
    )> = vec![
        ("openrouter", || Box::pin(providers::openrouter())),
        ("ollama", || Box::pin(providers::ollama_cloud())),
        ("opencode-go", || Box::pin(providers::opencode_go())),
        ("opencode-zen", || Box::pin(providers::opencode_zen())),
        ("cerebras", || Box::pin(providers::cerebras())),
    ];

    let selected: Vec<_> = all
        .into_iter()
        .filter(|(name, _)| {
            cli.only.is_empty() || cli.only.iter().any(|o| o.eq_ignore_ascii_case(name))
        })
        .collect();

    let mut set = tokio::task::JoinSet::new();
    for (idx, (_, f)) in selected.into_iter().enumerate() {
        set.spawn(async move { (idx, f().await) });
    }
    let mut ordered: Vec<Option<providers::ProviderResult>> =
        (0..set.len().max(0)).map(|_| None).collect();
    let total = ordered.len();
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok((idx, rows)) => {
                if idx < total {
                    ordered[idx] = Some(rows);
                }
            }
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
            Cell::new(row.provider),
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
