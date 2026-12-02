//! `lore`: thin CLI for LORE Core.

// lore-history: first kept snapshot pair (2026-10-02)
// lore-history: third snapshot after parser-reuse and O(e) hotspots (2026-10-18)
// lore-history: fourth snapshot after display grouping (2026-10-18)
// lore-history: fifth snapshot against clean base 1900 (2026-10-18)

mod banner;
mod cache;
mod call_graph;
mod check;
mod diff;
mod drift;
mod error;
mod graph;
mod gui;
mod history;
mod json_units;
mod memory_store;
mod rules;
mod scan;
mod structure;
mod suggest;
mod topology;
mod why;

use check::run_check;
use diff::run_diff;
use drift::run_drift;
use graph::run_graph;
use history::run_history;
use rules::run_rules_with_config;
use scan::run_scan;
use structure::run_structure;
use suggest::run_suggest;
use why::run_why;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser as ClapParser, Subcommand};

#[derive(Debug, ClapParser)]
#[command(
    name = "lore",
    bin_name = "lore",
    version,
    about = "LORE â€” structural memory for Rust codebases",
    after_help = "Quick start:\n  lore scan --root . . --out snap.json\n  lore rules snap.json\n  lore graph snap.json\n  lore diff old.json snap.json\n  bash scripts/lore-gate.sh .\n\nMemory loop (scan -> why -> history -> drift):\n  lore scan --root . . --memory .lore-memory\n  lore why --unit <UNIT_ID> --memory .lore-memory\n  lore history <UNIT_ID> --memory .lore-memory\n  lore drift --memory .lore-memory\n\nInstall (from repo root): cargo install --path lore-cli --force\n  (ensure ~/.cargo/bin is on PATH; do NOT run bare cargo install)\n\nEvidence loop (snapshot -> explain -> policy -> suggestions):\n  lore why --from <CALLER_ID> --snapshot snap.json\n  lore policy snap.json\n  lore suggest snap.json\n\nBare lore (no command) shows the identity banner. Depth: syntax-only call graph (unique names, scoped written facts, and simple use aliases), not a typechecker or security scanner.",
    arg_required_else_help = false
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Parse a tree into a snapshot JSON
    #[command(
        after_help = "Examples:\n  lore scan --root . . --out snap.json\n  lore scan --root . . --memory .lore-memory\n  lore scan --root . . --cache .lore-cache --out snap.json\nFlags: --root, --out, --memory, --cache, --json, -v/--verbose, --all-rs, --max-hotspots, --goos, --goarch, --go-tag"
    )]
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
        /// Append this scan to the file-backed LORE memory directory
        #[arg(long)]
        memory: Option<PathBuf>,
        /// Opt-in parse cache directory (default: no cache)
        #[arg(long)]
        cache: Option<PathBuf>,
        /// Explicit GOOS for Go build constraint evaluation (default: conservative exclude)
        #[arg(long)]
        goos: Option<String>,
        /// Explicit GOARCH for Go build constraint evaluation (default: conservative exclude)
        #[arg(long)]
        goarch: Option<String>,
        /// Explicit Go build tag (repeatable). With goos/goarch, evaluates build constraints.
        #[arg(long = "go-tag")]
        go_tags: Vec<String>,
    },
    /// Compare two snapshots (added/removed/changed)
    #[command(after_help = "Example: lore diff old.json snap.json")]
    Diff {
        old: PathBuf,
        new: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Track one UnitId across LORE memory (or a legacy snapshot folder)
    #[command(
        after_help = "Examples:\n  lore history <UNIT_ID> --memory .lore-memory\n  lore history <UNIT_ID> --dir ./snapshots   (legacy scan JSON folder)"
    )]
    History {
        unit_id: String,
        /// Legacy folder of scan JSON files
        #[arg(long, required_unless_present = "memory", conflicts_with = "memory")]
        dir: Option<PathBuf>,
        /// LORE memory directory written by `lore scan --memory`
        #[arg(long, conflicts_with = "dir")]
        memory: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Show architectural changes across memory snapshots
    #[command(
        after_help = "Examples:\n  lore drift --memory .lore-memory\n  lore drift --memory .lore-memory --json"
    )]
    Drift {
        /// LORE memory directory written by `lore scan --memory`
        #[arg(long)]
        memory: PathBuf,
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
    #[command(after_help = "Exit: 0 ok Â· 1 fail Â· 2 no package data")]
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
    /// Explain a file, a UnitId from memory/snapshot, or a call edge from scan evidence
    #[command(
        after_help = "Examples:\n  lore why lore-ir/src/reason.rs --limit 5\n  lore why --unit <UNIT_ID> --memory .lore-memory\n  lore why --unit <UNIT_ID> --memory .lore-memory --record\n  lore why --unit <UNIT_ID> --snapshot snap.json\n  lore why --from <CALLER_ID> --snapshot snap.json\n  lore why --from <CALLER_ID> --to <CALLEE_ID> --snapshot snap.json\nBoth forms read the deterministic call_evidence side table; they never touch git.\nWithout --to, every decision for the caller is shown, including missing edges."
    )]
    Why {
        /// Repository-relative file path
        #[arg(required_unless_present_any = ["unit", "from"], conflicts_with_all = ["unit", "from"])]
        path: Option<String>,
        /// UnitId to resolve through --memory or --snapshot
        #[arg(long, conflicts_with_all = ["path", "from"])]
        unit: Option<String>,
        /// Scan snapshot containing --unit or call_evidence
        #[arg(long, conflicts_with = "memory")]
        snapshot: Option<PathBuf>,
        /// Caller UnitId whose call decisions should be explained
        #[arg(long, requires = "snapshot", conflicts_with_all = ["path", "unit"])]
        from: Option<String>,
        /// Target UnitId of a Calls edge to explain
        #[arg(long, requires = "from")]
        to: Option<String>,
        /// LORE memory directory containing --unit (requires --unit)
        #[arg(long, requires = "unit", conflicts_with = "snapshot")]
        memory: Option<PathBuf>,
        /// Repository root (default: current directory)
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Max commits to harvest
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Harvest git reasons and persist them to the memory store
        #[arg(long, requires = "unit")]
        record: bool,
        #[arg(long)]
        json: bool,
    },
    /// List name-only call suggestions from a snapshot's evidence table
    #[command(
        after_help = "Examples:\n  lore suggest snap.json\n  lore suggest snap.json --json\nEvery row is a unique-method-owner proxy; it never changes the graph."
    )]
    Suggest {
        /// Scan snapshot containing call_evidence and units
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Show status of the local Lore GUI daemon
    GuiStatus,
    /// Stop the running Lore GUI daemon
    GuiStop,
    /// Launch the local live investigation GUI for a source folder
    #[command(
        after_help = "Example: lore gui C:/src/myproject --port 8765\nWatches the folder, rescans on change, and streams evidence to http://127.0.0.1:<port>/"
    )]
    Gui {
        /// Folder to watch and analyse
        path: PathBuf,
        /// Local HTTP port
        #[arg(long, default_value_t = 8765)]
        port: u16,
    },
    /// Render a deterministic, self-contained topology viewer (read-only)
    #[command(
        after_help = "Example: lore topology snap.json --out view.html\nReads the snapshot only; never edits the graph or source. Layout is computed deterministically in Rust."
    )]
    Topology {
        /// Scan snapshot JSON
        path: PathBuf,
        /// Output HTML file (default: topology.html)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Serve the interactive viewer locally at http://127.0.0.1:8765/
        #[arg(long, default_value_t = false)]
        serve: bool,
    },
    /// Check the call-graph evidence policy (optional heuristic cap)
    #[command(
        after_help = "Examples:\n  lore policy snap.json\n  lore policy snap.json --config lore.toml --json\nOnly [call_graph] max_heuristic_edges is enforced when configured."
    )]
    Policy {
        path: PathBuf,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        None => {
            if banner::should_print_banner() {
                banner::print_banner(env!("CARGO_PKG_VERSION"));
            } else {
                println!(
                    "LORE {} â€” Structural memory for codebases. Try lore --help",
                    env!("CARGO_PKG_VERSION")
                );
            }
            ExitCode::SUCCESS
        }
        Some(Cmd::Scan {
            path,
            root,
            json,
            verbose,
            max_hotspots,
            out,
            all_rs,
            memory,
            cache,
            goos,
            goarch,
            go_tags,
        }) => {
            match run_scan(
                &path,
                &crate::scan::ScanOptions {
                    root: root.as_deref(),
                    json,
                    verbose,
                    max_hotspots,
                    out: out.as_deref(),
                    all_rs,
                    memory: memory.as_deref(),
                    cache_dir: cache.as_deref(),
                    goos: goos.as_deref(),
                    goarch: goarch.as_deref(),
                    go_tags: &go_tags,
                },
            ) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::from(1)
                }
            }
        }
        Some(Cmd::Diff { old, new, json }) => match run_diff(&old, &new, json) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(1)
            }
        },
        Some(Cmd::History {
            unit_id,
            dir,
            memory,
            json,
        }) => match run_history(&unit_id, dir.as_deref(), memory.as_deref(), json) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(1)
            }
        },
        Some(Cmd::Drift { memory, json }) => match run_drift(&memory, json) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(1)
            }
        },
        Some(Cmd::Structure { path, json }) => match run_structure(&path, json) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(1)
            }
        },
        Some(Cmd::Rules {
            path,
            json,
            config,
            strict_config,
        }) => match run_rules_with_config(&path, json, config.as_deref(), strict_config) {
            Ok(code) => ExitCode::from(code as u8),
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(1)
            }
        },
        Some(Cmd::Graph { path, json }) => match run_graph(&path, json) {
            Ok(code) => ExitCode::from(code as u8),
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(1)
            }
        },
        Some(Cmd::Check {
            path,
            root,
            json,
            verbose,
            out,
            all_rs,
            no_structure,
            no_graph,
            config,
        }) => match run_check(
            &path,
            &crate::check::CheckOptions {
                root: root.as_deref(),
                json,
                verbose,
                all_rs,
                no_structure,
                no_graph,
                out: out.as_deref(),
                config: config.as_deref(),
            },
        ) {
            Ok(code) => ExitCode::from(code as u8),
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(1)
            }
        },
        Some(Cmd::Why {
            path,
            unit,
            snapshot,
            memory,
            dir,
            limit,
            record,
            json,
            from,
            to,
        }) => {
            let result = match (from.as_deref(), to.as_deref()) {
                (Some(from), Some(to)) => match snapshot.as_deref() {
                    Some(snapshot) => why::run_why_edge(from, to, snapshot, json),
                    None => Err(crate::error::CliError::InvalidPath(
                        "--from/--to require --snapshot <FILE>".to_string(),
                    )),
                },
                (Some(from), None) => match snapshot.as_deref() {
                    Some(snapshot) => why::run_why_callsite(from, snapshot, json),
                    None => Err(crate::error::CliError::InvalidPath(
                        "--from requires --snapshot <FILE>".to_string(),
                    )),
                },
                (None, None) => run_why(&crate::why::WhyOptions {
                    path: path.as_deref(),
                    unit: unit.as_deref(),
                    snapshot: snapshot.as_deref(),
                    memory: memory.as_deref(),
                    dir: dir.as_deref(),
                    limit,
                    json,
                    record,
                }),
                (None, Some(_)) => Err(crate::error::CliError::InvalidPath(
                    "--to requires --from".to_string(),
                )),
            };
            match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::from(1)
                }
            }
        }
        Some(Cmd::Suggest { path, json }) => match run_suggest(&path, json) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(1)
            }
        },
        Some(Cmd::GuiStatus) => match gui::gui_status() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(1)
            }
        },
        Some(Cmd::GuiStop) => match gui::gui_stop() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(1)
            }
        },
        Some(Cmd::Gui { path, port }) => match gui::run_gui(&path, port) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(1)
            }
        },
        Some(Cmd::Topology { path, out, serve }) => {
            match topology::run_topology(&path, out.as_deref(), serve) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::from(1)
                }
            }
        }
        Some(Cmd::Policy { path, config, json }) => {
            match rules::run_policy(&path, config.as_deref(), json) {
                Ok(code) => ExitCode::from(code as u8),
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::from(1)
                }
            }
        }
    }
}

#[cfg(test)]
mod help_tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn help_uses_stable_binary_name_and_documents_memory() {
        let mut cmd = Cli::command();
        let short = cmd.render_help().to_string();
        assert!(short.contains("Usage: lore [COMMAND]"), "{short}");
        assert!(!short.contains("lore.exe"), "{short}");
        assert!(short.contains("memory/snapshot"), "{short}");

        let long = cmd.render_long_help().to_string();
        assert!(long.contains("Memory loop"), "{long}");
        assert!(long.contains("lore scan --root . . --memory"), "{long}");
        assert!(long.contains("lore history <UNIT_ID> --memory"), "{long}");
        assert!(
            long.contains("lore why --unit <UNIT_ID> --memory"),
            "{long}"
        );
        assert!(long.contains("lore drift --memory"), "{long}");

        // --record is documented in the `why` subcommand's own help.
        let why_help = cmd
            .find_subcommand_mut("why")
            .expect("why subcommand exists")
            .render_long_help()
            .to_string();
        assert!(why_help.contains("--record"), "{why_help}");
        assert!(why_help.contains("persist"), "{why_help}");
        assert!(why_help.contains("--from <CALLER_ID>"), "{why_help}");
        assert!(why_help.contains("--to <CALLEE_ID>"), "{why_help}");
        assert!(why_help.contains("missing edges"), "{why_help}");
        assert!(why_help.contains("call_evidence"), "{why_help}");
    }
}
