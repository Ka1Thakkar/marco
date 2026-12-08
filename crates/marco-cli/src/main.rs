//! The `marco` command: index a codebase, export its state machines, print the graph schema.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use marco_graph::Graph;

mod serve;

#[derive(Parser)]
#[command(name = "marco", version, about = "Shows a codebase as state machines, data shapes and system diagrams, fully offline")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Index a workspace and write its graph (default: <root>/.marco/graph.json).
    Index {
        /// Workspace root.
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Where to write the graph; `-` for standard output.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Export state machines as Mermaid, Markdown or JSON.
    Export {
        /// Workspace root to index. Ignored with --graph.
        #[arg(default_value = ".")]
        root: PathBuf,
        #[arg(short, long, value_enum, default_value_t = Format::Markdown)]
        format: Format,
        /// Read an existing graph file instead of indexing.
        #[arg(long)]
        graph: Option<PathBuf>,
        /// Include value kinds (sets only written when a value is created), not just lifecycles.
        #[arg(long)]
        all: bool,
        /// Only machines with this name or id (repeatable).
        #[arg(long = "only")]
        only: Vec<String>,
        /// Write to a file instead of standard output.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Open the web UI on localhost.
    Serve {
        /// Workspace root to index, and to read source snippets from.
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Show an existing graph file instead of indexing (source snippets still come from ROOT).
        #[arg(long)]
        graph: Option<PathBuf>,
        #[arg(short, long, default_value_t = 7878)]
        port: u16,
    },
    /// Print the JSON Schema of the graph format.
    Schema {
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Mermaid,
    Markdown,
    Json,
}

fn write_out(output: Option<&Path>, text: &str) -> Result<()> {
    match output {
        None => print!("{text}"),
        Some(p) if p == Path::new("-") => print!("{text}"),
        Some(p) => {
            if let Some(dir) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
            }
            std::fs::write(p, text).with_context(|| format!("writing {}", p.display()))?;
        }
    }
    Ok(())
}

fn read_graph(p: &Path) -> Result<Graph> {
    let text = std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parsing {}", p.display()))
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Index { root, output } => {
            let start = std::time::Instant::now();
            let graph = marco_engine::index(&root)?;
            let output = output.unwrap_or_else(|| root.join(".marco").join("graph.json"));
            write_out(Some(&output), &(serde_json::to_string_pretty(&graph)? + "\n"))?;
            let lifecycles = graph.state_machines.iter().filter(|m| m.lifecycle).count();
            eprintln!(
                "Indexed {} files in {:.1}s: {} state machines ({} lifecycles). Wrote {}.",
                graph.workspace.files,
                start.elapsed().as_secs_f64(),
                graph.state_machines.len(),
                lifecycles,
                output.display()
            );
        }
        Command::Export { root, format, graph, all, only, output } => {
            let mut g: Graph = match graph {
                Some(p) => read_graph(&p)?,
                None => marco_engine::index(&root)?,
            };
            if !only.is_empty() {
                g.state_machines.retain(|m| only.iter().any(|o| o == &m.name || o == &m.id));
            }
            let text = match format {
                Format::Mermaid => marco_engine::export::mermaid_all(&g, all || !only.is_empty()),
                Format::Markdown => marco_engine::export::markdown(&g, all || !only.is_empty()),
                Format::Json => serde_json::to_string_pretty(&g)? + "\n",
            };
            write_out(output.as_deref(), &text)?;
        }
        Command::Serve { root, graph, port } => {
            let g = match graph {
                Some(p) => read_graph(&p)?,
                None => {
                    let start = std::time::Instant::now();
                    let g = marco_engine::index(&root)?;
                    eprintln!("Indexed {} files in {:.1}s.", g.workspace.files, start.elapsed().as_secs_f64());
                    g
                }
            };
            serve::Server::new(&g, Some(&root))?.run(port)?;
        }
        Command::Schema { output } => {
            write_out(output.as_deref(), &(serde_json::to_string_pretty(&marco_graph::json_schema())? + "\n"))?;
        }
    }
    Ok(())
}
