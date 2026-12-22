use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser, Debug)]
#[command(
    name = "dm-index",
    version,
    about = "Token-efficient DreamMaker (DM) codebase indexer and symbol slicer backed by dreammaker + SQLite"
)]
pub struct Cli {
    /// DM codebase root directory
    #[arg(long, global = true, env = "DM_INDEX_ROOT", default_value = ".")]
    pub root: PathBuf,

    /// Explicit .dme environment file (defaults to SpacemanDMM.toml or *.dme under --root)
    #[arg(long, global = true)]
    pub dme: Option<PathBuf>,

    /// SQLite index path (defaults to <cache_dir>/dm-index/<repo>-<hash>.sqlite)
    #[arg(long, global = true, env = "DM_INDEX_DB")]
    pub db: Option<PathBuf>,

    /// Emit structured JSON instead of compact text
    #[arg(long, global = true)]
    pub json: bool,

    /// Approximate token budget limit for query output (0 = unlimited)
    #[arg(long, global = true, default_value_t = 2000)]
    pub max_tokens: usize,

    /// Fail instead of automatically building/rebuilding stale index
    #[arg(long, global = true)]
    pub no_auto_index: bool,

    /// Fold calls to these macros in --code slices (e.g. --fold-macro LANG).
    /// When the first argument is a string literal key, later arguments are kept (except a lone `null`); otherwise folds to `MACRO(...)`.
    #[arg(long = "fold-macro", global = true)]
    pub fold_macros: Vec<String>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Build or rebuild the SQLite index from the DM environment
    Index {
        /// Rebuild even if the index matches the current upstream commit/mtime
        #[arg(long)]
        force: bool,
    },

    /// Show index metadata and freshness status
    Status,

    /// Fuzzy-search types, procs, and macros
    Find {
        /// Search query (substring or FTS5 terms)
        query: String,
        /// Restrict symbol kind
        #[arg(long, value_enum)]
        kind: Option<SymbolKind>,
        /// Filter by relative file path substring
        #[arg(long)]
        file: Option<String>,
        /// Maximum rows to consider
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },

    /// Show compact outline (types, procs, macros) of a single .dm file
    File {
        /// File path relative to --root (or unique path suffix)
        path: String,
    },

    /// Inspect one or more DM types (inheritance, vars, overrides, procs)
    Type {
        /// One or more type paths (/datum/...) or short type names (lidocaine)
        #[arg(required = true)]
        targets: Vec<String>,
        /// Include inherited vars and procs from parent types (skips /datum root by default)
        #[arg(long)]
        inherited: bool,
        /// Include /datum root type members when --inherited is set
        #[arg(long)]
        include_root: bool,
        /// Omit vars section
        #[arg(long)]
        no_vars: bool,
        /// Omit procs section
        #[arg(long)]
        no_procs: bool,
    },

    /// Inspect proc definitions/overrides and optionally slice source code
    Proc {
        /// One or more proc names (acid_act) or qualified paths (/mob/.../proc/acid_act or /mob/.../acid_act)
        #[arg(required = true)]
        targets: Vec<String>,
        /// Filter by owner type (exact match when starting with '/', subtree when ending with '/*', otherwise substring)
        #[arg(long)]
        owner: Option<String>,
        /// Filter by file path substring
        #[arg(long)]
        file: Option<String>,
        /// Slice and print the proc body from source
        #[arg(long)]
        code: bool,
        /// Compute a normalized XXH3-64 fingerprint of each proc body (ignores comments, whitespace, and --fold-macro args)
        #[arg(long)]
        hash: bool,
        /// Include ..() parent proc implementations recursively
        #[arg(long)]
        with_parents: bool,
        /// Control [macros] output in --code slices (smart, all, none)
        #[arg(long, value_enum, default_value_t = MacroMode::Smart)]
        macros: MacroMode,
        /// Keep comments in --code output (still folds --fold-macro)
        #[arg(long)]
        keep_comments: bool,
        /// Disable --fold-macro folding in --code output (still strips comments unless --keep-comments)
        #[arg(long)]
        no_fold: bool,
        /// Keep comments and disable --fold-macro folding (shorthand for --keep-comments --no-fold)
        #[arg(long)]
        raw: bool,
    },

    /// Look up one or more #define macros
    Macro {
        /// One or more macro names
        #[arg(required = true)]
        names: Vec<String>,
        /// Maximum nesting depth for expanding referenced macros (0 = disable)
        #[arg(long, default_value_t = crate::query::MAX_NESTED_MACRO_DEPTH)]
        depth: usize,
    },

    /// Look up one or more symbols of any kind (var, IDENT.member, /type.member, macro, type, proc)
    Get {
        /// One or more symbols or dotted expressions (e.g. SSmobs.wait, REM, /datum/reagent)
        #[arg(required = true)]
        symbols: Vec<String>,
    },

    /// Find references to a type path, proc, macro/signal, or member var
    Refs {
        /// Symbol name or type path
        symbol: String,
        /// Restrict reference kind
        #[arg(long, value_enum)]
        kind: Option<RefKind>,
        /// Filter by file path substring
        #[arg(long)]
        file: Option<String>,
    },

    /// List subtype hierarchy under a type path
    Children {
        /// Parent type path (e.g. /datum/reagent/medicine)
        type_path: String,
        /// Maximum subtype depth
        #[arg(long)]
        depth: Option<usize>,
    },

    /// Run a read-only SQL query against the SQLite index (or inspect its schema)
    Sql {
        /// Read-only SQL query (SELECT / WITH / EXPLAIN)
        #[arg(required_unless_present = "schema")]
        query: Option<String>,
        /// Print the SQLite table and index DDL schema
        #[arg(long)]
        schema: bool,
    },

    /// Inspect or clean the default SQLite index cache directory
    Cache {
        #[command(subcommand)]
        action: CacheCommand,
    },
}

#[derive(Subcommand, Debug)]
pub enum CacheCommand {
    /// List cached SQLite indexes in the default cache directory
    Ls,

    /// Remove orphan, corrupt, stale-schema, and stale temporary cache files
    Prune {
        /// Show what would be removed without deleting any files
        #[arg(long)]
        dry_run: bool,
        /// Also remove cached indexes whose mtime is older than N days
        #[arg(long, value_name = "DAYS")]
        older_than: Option<u64>,
    },

    /// Remove all cached SQLite indexes and temporary files from the default cache directory
    Clear {
        /// Show what would be removed without deleting any files
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum MacroMode {
    /// Filter out string tags, bitmasks, and long functional macro bodies (keep local macros)
    #[default]
    Smart,
    /// Include all referenced macros with full bodies
    All,
    /// Omit the [macros] footer
    None,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
pub enum RefKind {
    Type,
    Proc,
    Macro,
    Var,
}

impl RefKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RefKind::Type => "type",
            RefKind::Proc => "proc",
            RefKind::Macro => "macro",
            RefKind::Var => "var",
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
pub enum SymbolKind {
    Type,
    Proc,
    Macro,
    Var,
}

impl SymbolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SymbolKind::Type => "type",
            SymbolKind::Proc => "proc",
            SymbolKind::Macro => "macro",
            SymbolKind::Var => "var",
        }
    }
}
