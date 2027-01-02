use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

pub const DEFAULT_MAX_TOKENS: usize = 2000;

#[derive(Parser, Debug)]
#[command(
    name = "dm-index",
    version,
    about = "Token-efficient DreamMaker (DM) codebase indexer and symbol slicer backed by dreammaker + SQLite",
    after_long_help = "Cache & Auto-Refresh:\n  Default DB: <cache_dir>/dm-index/<repo>-<hash>-<head12>.sqlite in git repos (or <repo>-<hash>.sqlite\n  outside git), under $XDG_CACHE_HOME or ~/.cache on Linux, ~/Library/Caches on macOS, %LOCALAPPDATA%\n  on Windows. Switching between indexed commits reuses cached indexes; up to 3 most recently accessed\n  commits are kept per repo and .dme entry. Queries auto-build and auto-refresh on commit change (or\n  .dme mtime in non-git repos). After editing .dm files locally without committing, run `dm-index index --force`."
)]
pub struct Cli {
    /// DM codebase root directory
    #[arg(long, global = true, env = "DM_INDEX_ROOT", default_value = ".")]
    pub root: PathBuf,

    /// Explicit .dme environment file (defaults to SpacemanDMM.toml or *.dme under --root)
    #[arg(long, global = true)]
    pub dme: Option<PathBuf>,

    /// SQLite index path (defaults to <cache_dir>/dm-index/<repo>-<hash>-<head12>.sqlite)
    #[arg(long, global = true, env = "DM_INDEX_DB")]
    pub db: Option<PathBuf>,

    /// Emit structured JSON instead of compact text
    #[arg(long, global = true)]
    pub json: bool,

    /// Approximate token budget limit for query output (default: 2000 for text, 0 = unlimited for --json)
    #[arg(long, global = true)]
    pub max_tokens: Option<usize>,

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
    ///
    /// Displays index path, file size, recorded vs. current HEAD, stale/dirty status,
    /// and symbol counts. Never triggers a rebuild.
    Status,

    /// Fuzzy-search types, procs, macros, and top-level global vars
    ///
    /// Searches via FTS5 / substring matching across types, procs, macros, and
    /// top-level global vars (type_path = '').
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
    ///
    /// Separates own vars and procs; members in the primary definition file (def:) use
    /// [:line] shorthand while overrides and inherited members show their relative path.
    /// Accepts full type paths (/datum/...), subtree wildcards (/datum/species/*), or
    /// short names (ambiguous names list candidates).
    Type {
        /// One or more type paths (/datum/...), subtree wildcards (/datum/species/*), or short type names (lidocaine)
        #[arg(required = true)]
        targets: Vec<String>,
        /// Include inherited vars and procs from parent types (skips /datum root by default)
        #[arg(long)]
        inherited: bool,
        /// Include /datum root type members when --inherited is set
        #[arg(long)]
        include_root: bool,
        /// Filter vars to one or more names (comma-separated or repeatable)
        #[arg(long = "var", value_delimiter = ',')]
        vars: Vec<String>,
        /// Omit vars section
        #[arg(long)]
        no_vars: bool,
        /// Omit procs section
        #[arg(long)]
        no_procs: bool,
    },

    /// Inspect proc definitions/overrides and optionally slice source code
    ///
    /// Prints newest overrides first. When an exact type path does not override the proc,
    /// prints `inherited: <requested> -> <parent> [file:start-end]`.
    /// With --code, strips comments by default, applies --fold-macro, expands multi-line
    /// macro calls, and appends deduplicated [macros] and [vars] footers ([vars] resolves
    /// non-empty default values for referenced global fields such as SSmobs.wait).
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
        /// Control [macros] footer in --code slices (smart, all, none)
        ///
        /// smart (default): omits pure string tags & bitmasks, keeps signatures only for
        /// long functional macros, exempts same-file local macros, and expands nested macros.
        /// all: include all referenced macros with full bodies. none: omit [macros].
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
    ///
    /// Supports exact names and `*` wildcards (e.g. TRAIT_*). Returns definitions,
    /// parameter lists, file/line locations in load order, and statically evaluated
    /// scalar values (`eval_value` in --json, `(= ...)` in text when non-trivial).
    /// Nested macro dependencies are expanded under [macros] (up to --depth, 0 disables),
    /// and non-empty global field defaults referenced in macro bodies appear under [vars].
    Macro {
        /// One or more macro names or `*` wildcard patterns (e.g. TRAIT_*)
        #[arg(required = true)]
        names: Vec<String>,
        /// Maximum nesting depth for expanding referenced macros (0 = disable)
        #[arg(long, default_value_t = crate::query::MAX_NESTED_MACRO_DEPTH)]
        depth: usize,
    },

    /// Look up one or more symbols of any kind (var, IDENT.member, /type.member, macro, type, proc)
    ///
    /// Target resolution:
    ///   IDENT.member or /type/path.member -> effective inherited member var (including empty defaults) or proc/verb
    ///   Bare macro name                   -> delegates to `macro` (with nested [macros] and [vars])
    ///   Bare top-level global var         -> normalized declared type (or default) and definition location
    ///   /type/path or /type/proc/name     -> delegates to `type` or `proc --code --with-parents`
    #[command(verbatim_doc_comment)]
    Get {
        /// One or more symbols or dotted expressions (e.g. SSmobs.wait, REM, /datum/reagent)
        #[arg(required = true)]
        symbols: Vec<String>,
    },

    /// Find references to a type path, proc, macro/signal, or member var
    ///
    /// Supports exact lookups for type paths, bare proc names, macros/signals (COMSIG_*),
    /// and member vars (with --kind var, automatically filters out type declarations and local vars).
    /// Qualified member paths (/type/var, /type.var, /type/proc/name, /type/verb/name, /type/var/name,
    /// /proc/name, /var/name) automatically resolve to bare-name references ranked by relevance
    /// (hierarchy, co-ref, other) and include subtype var overrides.
    Refs {
        /// Symbol name or type path
        symbol: String,
        /// Restrict reference kind
        #[arg(long, value_enum)]
        kind: Option<RefKind>,
        /// Filter by file path substring
        #[arg(long)]
        file: Option<String>,
        /// Include the source line (or multi-line call expression) at each reference site
        #[arg(long, alias = "code")]
        snippet: bool,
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
    ///
    /// Auto-refreshes stale indexes, runs strictly read-only, and respects --max-tokens / --json.
    /// Run `dm-index sql --schema` first for full DDL (tables: meta, files, types, type_vars,
    /// procs, macros, refs, symbols_fts).
    ///
    /// Semantics not visible in the DDL:
    ///   type_vars  Own declarations/overrides per type only (no inheritance merge); use
    ///              `get /type.var` or `type --inherited` for effective values.
    ///              is_decl = 1 declares a new var, 0 overrides an inherited default.
    ///   refs.kind  One of type | proc | macro | var.
    #[command(verbatim_doc_comment)]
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

    /// Print output schemas for `--json` commands (compact TypeScript-style by default)
    ///
    /// Pass `--json` to emit standard JSON Schema (Draft 2020-12) for validators/tooling.
    /// Never requires or builds a DM index and ignores `--max-tokens`.
    /// Omit COMMAND to print schemas covering all commands.
    Schema {
        /// Command whose `--json` output schema to print
        #[arg(value_enum)]
        command: Option<SchemaTarget>,
    },
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
pub enum SchemaTarget {
    Index,
    Status,
    Find,
    File,
    Type,
    Proc,
    Macro,
    Get,
    Refs,
    Children,
    Sql,
    SqlSchema,
    CacheLs,
    CachePrune,
    CacheClear,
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

impl Cli {
    /// Effective token budget: explicit `--max-tokens` always wins; otherwise
    /// `--json` defaults to 0 (unlimited) and plain text defaults to `DEFAULT_MAX_TOKENS`.
    pub fn effective_max_tokens(&self) -> usize {
        self.max_tokens
            .unwrap_or(if self.json { 0 } else { DEFAULT_MAX_TOKENS })
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_max_tokens_defaults_by_output_format() {
        let text_default = Cli::parse_from(["dm-index", "status"]);
        assert_eq!(text_default.effective_max_tokens(), DEFAULT_MAX_TOKENS);

        let text_explicit = Cli::parse_from(["dm-index", "--max-tokens", "500", "status"]);
        assert_eq!(text_explicit.effective_max_tokens(), 500);

        let text_zero = Cli::parse_from(["dm-index", "--max-tokens", "0", "status"]);
        assert_eq!(text_zero.effective_max_tokens(), 0);

        let json_default = Cli::parse_from(["dm-index", "--json", "status"]);
        assert_eq!(json_default.effective_max_tokens(), 0);

        let json_explicit = Cli::parse_from(["dm-index", "--json", "--max-tokens", "60", "status"]);
        assert_eq!(json_explicit.effective_max_tokens(), 60);

        let json_zero = Cli::parse_from(["dm-index", "--json", "--max-tokens", "0", "status"]);
        assert_eq!(json_zero.effective_max_tokens(), 0);
    }
}
