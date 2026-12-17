//! `lore`: thin CLI for LORE Core.

// lore-history: first kept snapshot pair (2026-10-02)
// lore-history: third snapshot after parser-reuse and O(e) hotspots (2026-10-18)
// lore-history: fourth snapshot after display grouping (2026-10-18)
// lore-history: fifth snapshot against clean base 1900 (2026-10-18)

mod banner;
mod cache;
mod call_graph;
mod cargo_workspace;
mod check;
mod diff;
mod drift;
mod error;
mod go_workspace;
mod graph;
mod history;
mod impact;
mod json_units;
mod memory_store;
mod pipes;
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
use impact::run_impact;
use rules::run_rules_with_options;
use scan::run_scan;
use structure::run_structure;
use suggest::run_suggest;
use why::run_why;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{
    builder::styling::{AnsiColor, Effects, Styles},
    Parser as ClapParser, Subcommand,
};

fn cli_styles() -> Styles {
    Styles::styled()
        .header(AnsiColor::Green.on_default() | Effects::BOLD)
        .usage(AnsiColor::Green.on_default() | Effects::BOLD)
        .literal(AnsiColor::Cyan.on_default() | Effects::BOLD)
        .placeholder(AnsiColor::Cyan.on_default())
        .valid(AnsiColor::Green.on_default() | Effects::BOLD)
        .invalid(AnsiColor::Red.on_default() | Effects::BOLD)
        .error(AnsiColor::Red.on_default() | Effects::BOLD)
}

#[derive(Debug, ClapParser)]
#[command(
    name = "lore",
    bin_name = "lore",
    version,
    styles = cli_styles(),
    about = "Architecture and capability checks for Rust and Go, proven from source without a build",
    after_help = "Start here:\n  lore init                    write a starter lore.toml\n  lore check                   scan + rules + evidence policy for the current tree (CI gate)\n  lore check --sarif           same, as SARIF 2.1.0 for code-scanning annotations\n\nInspect a snapshot:\n  lore scan --out snap.json    write the deterministic snapshot the other commands read\n  lore rules snap.json         package, path and capability rules from lore.toml\n  lore pipes snap.json         external libraries reached, directly and transitively\n  lore impact snap.json --target src/core.rs\n  lore why --from A --to B --snapshot snap.json\n\nMemory loop (track over time):\n  lore scan --memory .lore-memory\n  lore drift --memory .lore-memory\n  lore history <UNIT_ID> --memory .lore-memory\n  lore why --unit <UNIT_ID> --memory .lore-memory --note \"ADR reason\"\n\nExit codes: 0 ok, 1 rule or policy failure (or an error), 2 usage error.\n\nProof or silence: an edge is reported only when its target is proven from\nsource text. Calls that cannot be proven are refused and listed in the\nsnapshot's call_evidence, never guessed.",
    arg_required_else_help = false
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Parse a Rust/Go tree into a deterministic snapshot JSON
    #[command(
        display_order = 3,
        after_help = "Examples:\n  lore scan --out snap.json\n  lore scan -j 4 --cache .lore-cache --out snap.json\n  lore scan --memory .lore-memory\n  lore scan --goos linux --goarch amd64 --out snap.json\n\nGo files guarded by build constraints are skipped unless --goos, --goarch\nor --go-tag say how to evaluate them; the summary line reports how many."
    )]
    Scan {
        /// Directory or .rs/.go file to scan
        #[arg(default_value = ".")]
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
        /// Worker threads for deterministic parallel parsing (default: auto; 1 = single-threaded)
        #[arg(long, short = 'j')]
        jobs: Option<usize>,
    },
    /// Compare two snapshots (added/removed/changed)
    #[command(
        display_order = 13,
        after_help = "Example: lore diff old.json snap.json"
    )]
    Diff {
        old: PathBuf,
        new: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Track one UnitId across LORE memory (or a legacy snapshot folder)
    #[command(
        display_order = 15,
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
    #[command(display_order = 14)]
    Drift {
        /// LORE memory directory written by `lore scan --memory`
        #[arg(long)]
        memory: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Summarize packages/units from a snapshot
    #[command(after_help = "Example: lore structure snap.json")]
    #[command(display_order = 10)]
    Structure {
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Check package and path layer rules (lore.toml)
    #[command(
        display_order = 4,
        after_help = "Exit: 0 ok | 1 fail | 2 no package data"
    )]
    Rules {
        path: PathBuf,
        #[arg(long)]
        json: bool,
        /// Emit SARIF 2.1.0 for GitHub Code Scanning / PR annotations
        #[arg(long, conflicts_with = "json")]
        sarif: bool,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long, default_value_t = false)]
        strict_config: bool,
    },
    /// Emit package dependency graph (Mermaid)
    #[command(after_help = "Example: lore graph snap.json")]
    #[command(display_order = 11)]
    Graph {
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Scan, then apply lore.toml rules and the evidence policy (the CI gate)
    #[command(
        display_order = 2,
        after_help = "Examples:\n  lore check\n  lore check services/api --config lore.toml\n  lore check -j 4 --sarif > lore.sarif\n  lore check --goos linux --goarch amd64\n  lore check --strict          fail if any file was skipped or partially parsed\n\nExit codes: 0 all rules and the policy hold, 1 a rule or policy failed\n(or the scan errored), 2 usage error."
    )]
    Check {
        /// Directory or .rs/.go file to check
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Identity root (default: nearest .git ancestor, else nearest Cargo.toml)
        #[arg(long)]
        root: Option<PathBuf>,
        /// Emit one JSON object with the verdict and every failure
        #[arg(long)]
        json: bool,
        /// Emit SARIF 2.1.0 for GitHub Code Scanning / PR annotations
        #[arg(long, conflicts_with = "json")]
        sarif: bool,
        /// Also print the structure summary and the package graph
        #[arg(long, short = 'v')]
        verbose: bool,
        /// Keep the scan snapshot at this path (default: a temporary file)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Scan all .rs except target/ and .git/ (no cargo filter)
        #[arg(long, default_value_t = false)]
        all_rs: bool,
        /// With --verbose: omit the structure summary
        #[arg(long, default_value_t = false)]
        no_structure: bool,
        /// With --verbose: omit the package graph
        #[arg(long, default_value_t = false)]
        no_graph: bool,
        /// Policy file (default: lore.toml at the root, else built-in defaults)
        #[arg(long)]
        config: Option<PathBuf>,
        /// Fail when any file was skipped or only partially parsed, since no
        /// rule saw that code
        #[arg(long, default_value_t = false)]
        strict: bool,
        /// Opt-in parse cache directory (default: no cache)
        #[arg(long)]
        cache: Option<PathBuf>,
        /// Explicit GOOS for Go build constraint evaluation (default: conservative exclude)
        #[arg(long)]
        goos: Option<String>,
        /// Explicit GOARCH for Go build constraint evaluation (default: conservative exclude)
        #[arg(long)]
        goarch: Option<String>,
        /// Explicit Go build tag (repeatable)
        #[arg(long = "go-tag")]
        go_tags: Vec<String>,
        /// Worker threads for deterministic parallel parsing (default: auto; 1 = single-threaded)
        #[arg(long, short = 'j')]
        jobs: Option<usize>,
    },
    /// Explain a file, a unit from memory/snapshot, or a call decision from scan evidence
    #[command(
        display_order = 8,
        after_help = "Examples:\n  lore why lore-ir/src/reason.rs --limit 5\n  lore why --from run_scan --snapshot snap.json\n  lore why --from <CALLER_ID> --to <CALLEE_ID> --snapshot snap.json\n  lore why --unit <UNIT_ID> --memory .lore-memory [--record]\n\nReads the deterministic call_evidence side table without touching git.\nWithout --to, every decision for the caller is shown, including missing edges.\nSelectors (--from, --to, --unit --snapshot) accept: full 64-char UnitId | unique hex prefix (>=6 chars) | file::name | unique unit name."
    )]
    Why {
        /// Repository-relative file path
        #[arg(required_unless_present_any = ["unit", "from"], conflicts_with_all = ["unit", "from"])]
        path: Option<String>,
        /// Unit selector (UnitId, hex prefix, file::name, or unique name)
        #[arg(long, conflicts_with_all = ["path", "from"])]
        unit: Option<String>,
        /// Scan snapshot containing --unit or call_evidence
        #[arg(long, conflicts_with = "memory")]
        snapshot: Option<PathBuf>,
        /// Caller selector (UnitId, hex prefix, file::name, or unique name)
        #[arg(long, requires = "snapshot", conflicts_with_all = ["path", "unit"])]
        from: Option<String>,
        /// Callee selector (UnitId, hex prefix, file::name, or unique name)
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
        /// Record a manual architectural decision note in memory for --unit
        #[arg(
            long,
            requires = "unit",
            requires = "memory",
            conflicts_with = "record"
        )]
        note: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List name-only call suggestions from a snapshot's evidence table
    #[command(
        after_help = "Examples:\n  lore suggest snap.json\n  lore suggest snap.json --json\nEvery row is a unique-method-owner proxy; it never changes the graph."
    )]
    #[command(display_order = 9)]
    Suggest {
        /// Scan snapshot containing call_evidence and units
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// List external libraries reached from the workspace (direct + transitive)
    #[command(
        display_order = 6,
        after_help = "Examples:\n  lore pipes snap.json\n  lore pipes snap.json --ext std::fs\n  lore pipes snap.json --target lore-cli/src/check.rs --json"
    )]
    Pipes {
        /// Scan snapshot JSON produced by `lore scan --out`
        snapshot: PathBuf,
        /// Show all external libraries reachable from a file, directory, or unit
        #[arg(long, conflicts_with = "ext")]
        target: Option<String>,
        /// Show all direct and transitive callers of an external library (e.g. std::fs, net/http)
        #[arg(long, conflicts_with = "target")]
        ext: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Render a deterministic, self-contained topology HTML viewer (read-only)
    #[command(
        display_order = 12,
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
    /// Scaffold a starter lore.toml architectural & capability policy file
    #[command(
        display_order = 1,
        after_help = "Examples:\n  lore init\n  lore init --path lore.toml --force"
    )]
    Init {
        /// Output path for the starter config (default: lore.toml)
        #[arg(long, default_value = "lore.toml")]
        path: PathBuf,
        /// Overwrite an existing file
        #[arg(long, default_value_t = false)]
        force: bool,
    },
    /// Check the call-graph evidence policy (optional heuristic cap)
    #[command(
        display_order = 5,
        after_help = "Examples:\n  lore policy snap.json\n  lore policy snap.json --config lore.toml --json\nOnly [call_graph] max_heuristic_edges is enforced when configured."
    )]
    Policy {
        path: PathBuf,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Compute proven impact and honest uncertainty boundary for target files or units
    #[command(
        display_order = 7,
        after_help = "Examples:\n  lore impact snap.json --target lore-cli/src/scan.rs\n  lore impact snap.json --git-diff HEAD~1..HEAD --json\n  lore impact snap.json --target lore-cli/src/rules.rs --depth 4 --json"
    )]
    Impact {
        /// Scan snapshot JSON
        path: PathBuf,
        /// Target file path, directory prefix, unit name, or unit ID (repeatable)
        #[arg(long, required_unless_present = "git_diff")]
        target: Vec<String>,
        /// Derive changed target files automatically from `git diff --name-only <REV_RANGE>`
        #[arg(long)]
        git_diff: Option<String>,
        /// Repository root for `--git-diff` (default: current directory)
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Max transitive caller depth (default: 3)
        #[arg(long, default_value_t = 3)]
        depth: usize,
        #[arg(long)]
        json: bool,
    },
}

fn run_init(path: &std::path::Path, force: bool) -> Result<(), crate::error::CliError> {
    if path.exists() && !force {
        return Err(crate::error::CliError::InvalidPath(format!(
            "{} already exists (pass --force to overwrite)",
            path.display()
        )));
    }
    let template = r#"# Lore architectural & capability policy
# Run: lore check . -j 4
# SARIF: lore check . -j 4 --sarif > lore.sarif

[package_rules]
# Forbid direct crate/package dependencies: ["from_pkg", "to_pkg"]
forbid = []

[path_rules]
# Direct intra-crate boundary rules: ["src/domain", "src/infra"]
forbid = []
# Transitive leak detection (multi-hop A -> B -> C with shortest proof chain)
forbid_transitive = []

[capability_rules]
# Forbid direct or transitive access to external libraries (e.g. std::fs, net/http)
# forbid = [["src/domain", "std::fs"]]
forbid = []

[call_graph]
# Keep zero silent heuristic guesses
max_heuristic_edges = 0
"#;
    std::fs::write(path, template)?;
    println!("lore init: created {}", path.display());
    Ok(())
}

fn install_broken_pipe_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = info.to_string();
        if msg.contains("Broken pipe") || msg.contains("os error 32") {
            std::process::exit(0);
        }
        default_hook(info);
    }));
}

fn main() -> ExitCode {
    install_broken_pipe_hook();
    let cli = Cli::parse();
    match cli.command {
        None => {
            // No command: the logo on a terminal, then the same help `--help`
            // prints, so the next step is always on screen.
            if banner::should_print_banner() {
                banner::print_banner(env!("CARGO_PKG_VERSION"));
                println!();
            }
            if let Err(err) = <Cli as clap::CommandFactory>::command().print_help() {
                // `lore | head` closes the pipe early; that is not an error.
                if err.kind() != std::io::ErrorKind::BrokenPipe {
                    eprintln!("error: {err}");
                    return ExitCode::from(1);
                }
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
            jobs,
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
                    jobs,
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
            sarif,
            config,
            strict_config,
        }) => match run_rules_with_options(&path, json, sarif, config.as_deref(), strict_config) {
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
            sarif,
            verbose,
            out,
            all_rs,
            no_structure,
            no_graph,
            config,
            strict,
            cache,
            goos,
            goarch,
            go_tags,
            jobs,
        }) => match run_check(
            &path,
            &crate::check::CheckOptions {
                root: root.as_deref(),
                json,
                sarif,
                verbose,
                all_rs,
                no_structure,
                no_graph,
                out: out.as_deref(),
                config: config.as_deref(),
                strict,
                cache_dir: cache.as_deref(),
                goos: goos.as_deref(),
                goarch: goarch.as_deref(),
                go_tags: &go_tags,
                jobs,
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
            note,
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
                    note: note.as_deref(),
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
        Some(Cmd::Pipes {
            snapshot,
            target,
            ext,
            json,
        }) => match pipes::run_pipes(&snapshot, target.as_deref(), ext.as_deref(), json) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(1)
            }
        },
        Some(Cmd::Init { path, force }) => match run_init(&path, force) {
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
        Some(Cmd::Impact {
            path,
            target,
            git_diff,
            dir,
            depth,
            json,
        }) => match run_impact(
            &path,
            &target,
            git_diff.as_deref(),
            dir.as_deref(),
            depth,
            json,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(1)
            }
        },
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
        assert!(long.contains("lore scan --memory"), "{long}");
        assert!(long.contains("Exit codes: 0 ok"), "{long}");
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

    #[test]
    fn scan_and_check_default_to_the_current_directory() {
        for command in ["scan", "check"] {
            let cli = Cli::try_parse_from(["lore", command]).expect("path is optional");
            let path = match cli.command {
                Some(Cmd::Scan { path, .. }) | Some(Cmd::Check { path, .. }) => path,
                other => panic!("unexpected command: {other:?}"),
            };
            assert_eq!(path, PathBuf::from("."), "{command}");
        }
    }

    #[test]
    fn check_accepts_the_go_build_context_flags_scan_accepts() {
        let cli = Cli::try_parse_from([
            "lore",
            "check",
            "--goos",
            "linux",
            "--goarch",
            "amd64",
            "--go-tag",
            "integration",
            "-v",
        ])
        .expect("check takes the scan build-context flags");
        match cli.command {
            Some(Cmd::Check {
                goos,
                goarch,
                go_tags,
                verbose,
                ..
            }) => {
                assert_eq!(goos.as_deref(), Some("linux"));
                assert_eq!(goarch.as_deref(), Some("amd64"));
                assert_eq!(go_tags, vec!["integration".to_string()]);
                assert!(verbose);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn every_check_option_is_documented() {
        let mut cmd = Cli::command();
        let check = cmd.find_subcommand_mut("check").expect("check exists");
        for arg in check.get_arguments() {
            assert!(
                arg.get_help().is_some(),
                "check argument `{}` has no help text",
                arg.get_id()
            );
        }
    }
}
