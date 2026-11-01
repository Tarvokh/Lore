//! `lore`: thin CLI for LORE Core.

// lore-history: first kept snapshot pair (2026-10-02)
// lore-history: third snapshot after parser-reuse and O(e) hotspots (2026-10-18)
// lore-history: fourth snapshot after display grouping (2026-10-18)
// lore-history: fifth snapshot against clean base 1900 (2026-10-18)

mod banner;
mod error;
mod json_units;
mod scan;
mod diff;
mod history;
mod structure;
mod rules;
mod check;
mod graph;

use check::run_check;
use scan::run_scan;
use diff::run_diff;
use history::run_history;
use structure::run_structure;
use rules::run_rules_with_config;
use graph::run_graph;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser as ClapParser, Subcommand};

#[derive(Debug, ClapParser)]
#[command(name = "lore", version, about = "LORE — structural memory for Rust codebases", after_help = "Quick start:\n  lore scan --root . . --out snap.json\n  lore rules snap.json\n  lore graph snap.json\n  lore diff old.json snap.json\n  bash scripts/lore-gate.sh .\n\nInstall (from repo root): cargo install --path lore-cli --force\n  (ensure ~/.cargo/bin is on PATH; do NOT run bare cargo install)\n\nBare lore (no command) shows the identity banner. Depth: no call graph, not a typechecker or security scanner.", arg_required_else_help = false)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Parse a tree into a snapshot JSON
    #[command(after_help = "Example: lore scan --root . . --out snap.json\nFlags: --root, --out, --json, -v/--verbose, --all-rs, --max-hotspots")]
    Scan {
        /// Directory or .rs file to scan
        path: PathBuf,
        /// Identity root (default: nearest .git ancestor)
        #[arg(long)]
        root: Option<PathBuf>,
        /// Emit JSON instead of text
        #[arg(long)]
        json: bool,
        /// Full report (default is one quiet line)
        #[arg(long, short = 'v', default_value_t = false)]
        verbose: bool,
        /// Max hotspots to display
        #[arg(long, default_value_t = 3)]
        max_hotspots: usize,
        /// Write JSON snapshot to file
        #[arg(long)]
        out: Option<PathBuf>,
        /// Scan all .rs except target/ and .git/ (no cargo filter)
        #[arg(long, default_value_t = false)]
        all_rs: bool,
    },
    /// Compare two snapshots (added/removed/changed)
    #[command(after_help = "Example: lore diff old.json snap.json")]
    Diff {
        old: PathBuf,
        new: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Track one UnitId across snapshot files
    #[command(after_help = "Example: lore history <UNIT_ID> --dir ./snapshots")]
    History {
        unit_id: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Summarize packages/units from a snapshot
    #[command(after_help = "Example: lore structure snap.json")]
    Structure {
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Check package layer rules (lore.toml)
    #[command(after_help = "Exit: 0 ok · 1 fail · 2 no package data")]
    Rules {
        path: PathBuf,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long, default_value_t = false)]
        strict_config: bool,
    },
    /// Emit package dependency graph (Mermaid)
    #[command(after_help = "Example: lore graph snap.json")]
    Graph {
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// One-shot scan + rules (optional structure/graph)
    #[command(after_help = "Example: lore check .  |  lore check . --out snap.json")]
    Check {
        path: PathBuf,
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        verbose: bool,
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long, default_value_t = false)]
        all_rs: bool,
        #[arg(long, default_value_t = false)]
        no_structure: bool,
        #[arg(long, default_value_t = false)]
        no_graph: bool,
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        None => {
            if banner::should_print_banner() {
                banner::print_banner(env!("CARGO_PKG_VERSION"));
            } else {
                println!("LORE {} — Structural memory for codebases. Try lore --help", env!("CARGO_PKG_VERSION"));
            }
            ExitCode::SUCCESS
        }
        Some(Cmd::Scan { path, root, json, verbose, max_hotspots, out, all_rs }) => {
            match run_scan(&path, root.as_deref(), json, verbose, max_hotspots, out.as_deref(), all_rs) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => { eprintln!("error: {err}"); ExitCode::from(1) }
            }
        }
        Some(Cmd::Diff { old, new, json }) => match run_diff(&old, &new, json) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => { eprintln!("error: {err}"); ExitCode::from(1) }
        },
        Some(Cmd::History { unit_id, dir, json }) => match run_history(&unit_id, &dir, json) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => { eprintln!("error: {err}"); ExitCode::from(1) }
        },
        Some(Cmd::Structure { path, json }) => match run_structure(&path, json) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => { eprintln!("error: {err}"); ExitCode::from(1) }
        },
        Some(Cmd::Rules { path, json, config, strict_config }) => match run_rules_with_config(&path, json, config.as_deref(), strict_config) {
            Ok(code) => ExitCode::from(code as u8),
            Err(err) => { eprintln!("error: {err}"); ExitCode::from(1) }
        },
        Some(Cmd::Graph { path, json }) => match run_graph(&path, json) {
            Ok(code) => ExitCode::from(code as u8),
            Err(err) => { eprintln!("error: {err}"); ExitCode::from(1) }
        },
        Some(Cmd::Check { path, root, json, verbose, out, all_rs, no_structure, no_graph, config }) => match run_check(&path, root.as_deref(), json, verbose, all_rs, no_structure, no_graph, out.as_deref(), config.as_deref()) {
            Ok(code) => ExitCode::from(code as u8),
            Err(err) => { eprintln!("error: {err}"); ExitCode::from(1) }
        },
    }
}
