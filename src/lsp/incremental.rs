//! Per-root bounded cache for incremental AST fragment reuse.
//!
//! The cache stores only clean top-level AST items extracted from the most
//! recent successful analysis of a root. It never stores a `PreparedSource`,
//! `SourceManager`, source map, rendered diagnostic or document snapshot: a
//! retained fragment is validated against the *current* prepared text and the
//! current parser options by the parser itself before it is used, so stale
//! provenance cannot leak into a later analysis.
//!
//! Ownership is per root and the worker thread is the only writer. Entries are
//! replaced after every successful analysis (old revisions do not accumulate),
//! dropped on document close and evicted least-recently-used when the global
//! retained-byte budget is exceeded.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use url::Url;

use crate::ast::reuse::{AstReuseStats, ReuseSource};
use crate::config::LintConfig;
use crate::preprocessor::PreprocessDialect;

/// Maximum retained fragments for one root.
pub(crate) const MAX_FRAGMENTS_PER_ROOT: usize = 4_096;
/// Estimated retained-byte budget for one root.
pub(crate) const MAX_RETAINED_BYTES_PER_ROOT: usize = 8 * 1024 * 1024;
/// Estimated retained-byte budget across every root.
pub(crate) const MAX_RETAINED_BYTES_TOTAL: usize = 32 * 1024 * 1024;

/// Internal environment check. Setting
/// `NEOLINT_LSP_INCREMENTAL_AST_REUSE` to `0`, `false`, `off` or `disabled`
/// forces the full-analysis fallback for differential testing and benchmarks.
/// This is not a user-facing CLI or configuration setting.
pub(crate) fn incremental_ast_reuse_enabled() -> bool {
    match std::env::var_os("NEOLINT_LSP_INCREMENTAL_AST_REUSE") {
        None => true,
        Some(value) => {
            let value = value.to_string_lossy();
            !matches!(value.as_ref(), "0" | "false" | "off" | "disabled" | "no")
        }
    }
}

/// Internal metrics logging switch for benchmarks and tests.
pub(crate) fn incremental_stats_logging_enabled() -> bool {
    std::env::var_os("NEOLINT_LSP_INCREMENTAL_AST_REUSE_STATS").is_some()
}

/// Emit one internal benchmark/test metrics line when the logging switch is on.
pub(crate) fn log_analysis(root: &Url, reuse: AstReuseStats, cache: &IncrementalAstCache) {
    if !incremental_stats_logging_enabled() {
        return;
    }
    let stats = cache.stats();
    eprintln!(
        "neolint-lsp incremental-ast root={root} reused={} parsed={} reused_bytes={} parsed_bytes={} retained_entries={} retained_fragments={} retained_bytes={} lookup_hits={} lookup_misses={} env_invalidations={} evictions={} close_drops={} full_fallbacks={}",
        reuse.fragments_reused,
        reuse.fragments_parsed,
        reuse.reused_bytes,
        reuse.parsed_bytes,
        cache.retained_entries(),
        cache.retained_fragments(),
        cache.retained_bytes(),
        stats.hits,
        stats.misses,
        stats.environment_invalidations,
        stats.evictions,
        stats.dropped_on_close,
        stats.full_fallbacks,
    );
}

/// Inputs that can change the unit's prepared text or its parser gates before
/// a parse. Prepared text and parser options are additionally validated by the
/// parser itself, so this environment is a conservative cache-lifetime key, not
/// the only correctness check.
///
/// Invalidation matrix (full table in
/// `docs/architecture/lsp-incremental-analysis.md`):
/// - root edit: exact unchanged top-level items are reused, everything else is
///   reparsed;
/// - macro/include/conditional change: preprocessing reruns and items are
///   matched against the new prepared text;
/// - dialect/preprocessing/include-dir change: this environment differs, so the
///   entry is dropped;
/// - parser gate change: the retained source's `AstParseOptions` differ and the
///   parser refuses every item;
/// - target/config/rule change: only syntax is retained; semantics and the
///   editor index are always recomputed;
/// - close/workspace removal: the worker drops the root entry;
/// - over budget: the root entry is dropped or LRU-evicted, and the full parser
///   runs on the next analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AstCacheEnvironment {
    preprocess_enabled: bool,
    dialect: PreprocessDialect,
    include_dirs: Vec<PathBuf>,
}

impl AstCacheEnvironment {
    pub(crate) fn from_config(config: &LintConfig) -> Self {
        Self {
            preprocess_enabled: config.preprocess_enabled(),
            dialect: config.dialect(),
            include_dirs: config.include_dirs().to_vec(),
        }
    }
}

/// Deterministic internal cache counters.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IncrementalCacheStats {
    pub(crate) hits: u64,
    pub(crate) misses: u64,
    pub(crate) environment_invalidations: u64,
    pub(crate) stores: u64,
    pub(crate) evictions: u64,
    pub(crate) dropped_on_close: u64,
    /// Successful analyses that reused no fragment (the full-analysis fallback).
    pub(crate) full_fallbacks: u64,
}

struct RootEntry {
    environment: AstCacheEnvironment,
    source: Arc<ReuseSource>,
    retained_bytes: usize,
    retained_fragments: usize,
}

/// Per-root retained AST-fragment cache.
#[derive(Default)]
pub(crate) struct IncrementalAstCache {
    roots: HashMap<Url, RootEntry>,
    /// Least-recently-used first.
    order: VecDeque<Url>,
    total_bytes: usize,
    retained_fragments: usize,
    stats: IncrementalCacheStats,
    last_reuse: Option<(Url, AstReuseStats)>,
}

impl IncrementalAstCache {
    /// Take a validated reuse source out of the cache for one analysis.
    ///
    /// Reused items are moved out of the retained AST, so an analysis needs
    /// unique ownership. A changed preprocessing environment drops the entry;
    /// parser options and exact prepared-source content are re-checked by the
    /// parser for every item. The entry stays out of the cache until the
    /// analysis commits a new source; a cancelled or failed analysis simply
    /// rebuilds it on the next successful run.
    pub(crate) fn checkout(
        &mut self,
        root: &Url,
        environment: &AstCacheEnvironment,
    ) -> Option<Arc<ReuseSource>> {
        let Some(entry) = self.roots.get(root) else {
            self.stats.misses = self.stats.misses.saturating_add(1);
            return None;
        };
        if &entry.environment != environment {
            self.remove_entry(root);
            self.stats.environment_invalidations =
                self.stats.environment_invalidations.saturating_add(1);
            return None;
        }
        let entry = self.remove_entry(root)?;
        self.stats.hits = self.stats.hits.saturating_add(1);
        Some(entry.source)
    }

    /// Replace a root's retained fragments after a successful analysis.
    pub(crate) fn store(
        &mut self,
        root: &Url,
        environment: AstCacheEnvironment,
        source: Arc<ReuseSource>,
        reuse: AstReuseStats,
    ) {
        self.store_with_limits(
            root,
            environment,
            source,
            reuse,
            MAX_FRAGMENTS_PER_ROOT,
            MAX_RETAINED_BYTES_PER_ROOT,
            MAX_RETAINED_BYTES_TOTAL,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn store_with_limits(
        &mut self,
        root: &Url,
        environment: AstCacheEnvironment,
        source: Arc<ReuseSource>,
        reuse: AstReuseStats,
        max_fragments: usize,
        max_bytes_per_root: usize,
        max_bytes_total: usize,
    ) {
        let retained_fragments = source.item_count();
        let retained_bytes = source.estimated_bytes();
        if retained_fragments == 0
            || retained_fragments > max_fragments
            || retained_bytes > max_bytes_per_root
        {
            self.remove_entry(root);
            return;
        }
        let entry = RootEntry {
            environment,
            source,
            retained_bytes,
            retained_fragments,
        };
        if let Some(previous) = self.roots.insert(root.clone(), entry) {
            self.total_bytes = self.total_bytes.saturating_sub(previous.retained_bytes);
            self.retained_fragments = self
                .retained_fragments
                .saturating_sub(previous.retained_fragments);
        } else {
            self.order.push_back(root.clone());
        }
        self.retained_fragments = self.retained_fragments.saturating_add(retained_fragments);
        self.total_bytes = self.total_bytes.saturating_add(retained_bytes);
        self.touch(root);
        self.stats.stores = self.stats.stores.saturating_add(1);
        if reuse.fragments_reused == 0 {
            self.stats.full_fallbacks = self.stats.full_fallbacks.saturating_add(1);
        }
        self.last_reuse = Some((root.clone(), reuse));
        self.evict_to_budget(max_bytes_total);
    }

    /// Drop one root's cache state on document close or workspace removal.
    pub(crate) fn close_root(&mut self, root: &Url) {
        if self.remove_entry(root).is_some() {
            self.stats.dropped_on_close = self.stats.dropped_on_close.saturating_add(1);
        }
    }

    fn remove_entry(&mut self, root: &Url) -> Option<RootEntry> {
        self.order.retain(|candidate| candidate != root);
        let entry = self.roots.remove(root)?;
        self.total_bytes = self.total_bytes.saturating_sub(entry.retained_bytes);
        self.retained_fragments = self
            .retained_fragments
            .saturating_sub(entry.retained_fragments);
        Some(entry)
    }

    /// Retained entry count (test/benchmark evidence).
    pub(crate) fn retained_entries(&self) -> usize {
        self.roots.len()
    }

    /// Estimated retained bytes (test/benchmark evidence).
    pub(crate) fn retained_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Retained fragment count across every root (test/benchmark evidence).
    pub(crate) fn retained_fragments(&self) -> usize {
        self.retained_fragments
    }

    /// Cache counters (test/benchmark evidence).
    pub(crate) fn stats(&self) -> IncrementalCacheStats {
        self.stats
    }

    /// Counters for the most recent successful analysis (benchmark evidence).
    #[allow(dead_code)]
    pub(crate) fn last_reuse(&self) -> Option<(&Url, AstReuseStats)> {
        self.last_reuse.as_ref().map(|(root, stats)| (root, *stats))
    }

    fn touch(&mut self, root: &Url) {
        self.order.retain(|candidate| candidate != root);
        self.order.push_back(root.clone());
    }

    fn evict_to_budget(&mut self, max_bytes_total: usize) {
        while self.total_bytes > max_bytes_total {
            let Some(oldest) = self.order.front().cloned() else {
                break;
            };
            // Never evict the entry that was just stored when it is the only
            // one left; a single root is already bounded by its per-root budget.
            if self.order.len() == 1 {
                break;
            }
            self.remove_entry(&oldest);
            self.stats.evictions = self.stats.evictions.saturating_add(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancellation::AnalysisCancellationToken;

    fn config(dialect: PreprocessDialect) -> LintConfig {
        let mut config = LintConfig::default();
        config.set_dialect(dialect);
        config
    }

    fn environment(dialect: PreprocessDialect) -> AstCacheEnvironment {
        AstCacheEnvironment::from_config(&config(dialect))
    }

    fn reuse_source(script: &str) -> Arc<ReuseSource> {
        let text: Arc<str> = Arc::from(script);
        let (tokens, lexical) = crate::lex(&text);
        assert!(lexical.is_empty());
        let output = crate::ast::parse_ast_with_options_cancellable_reusing(
            &tokens,
            &text,
            None,
            crate::ast::AstParseOptions::lsl(),
            &AnalysisCancellationToken::new(),
        )
        .expect("parse was not cancelled");
        Arc::new(ReuseSource::from_parse(
            Arc::new(output.ast),
            text,
            crate::ast::AstParseOptions::lsl(),
            &output.diagnostics,
            &output.item_token_ranges,
            &output.item_has_diagnostics,
            &tokens,
        ))
    }

    fn multi_item_source() -> Arc<ReuseSource> {
        reuse_source("integer a;\ninteger b;\ninteger c;\n\ndefault { state_entry() {} }\n")
    }

    fn single_item_source() -> Arc<ReuseSource> {
        reuse_source("integer a;\n\ndefault { state_entry() {} }\n")
    }

    fn store(cache: &mut IncrementalAstCache, root: &Url, env: &AstCacheEnvironment) {
        cache.store(
            root,
            env.clone(),
            multi_item_source(),
            AstReuseStats::default(),
        );
    }

    #[test]
    fn environment_key_tracks_dialect_and_include_dirs() {
        let lsl = environment(PreprocessDialect::Lsl);
        let firestorm = environment(PreprocessDialect::Firestorm);
        assert_ne!(lsl, firestorm);

        let mut with_include = config(PreprocessDialect::Lsl);
        with_include.set_include_dirs(vec![PathBuf::from("includes")]);
        assert_ne!(lsl, AstCacheEnvironment::from_config(&with_include));
    }

    #[test]
    fn lookup_invalidates_on_environment_change_and_close_drops_state() {
        let uri = Url::parse("file:///tmp/a.lsl").unwrap();
        let mut cache = IncrementalAstCache::default();
        let lsl = environment(PreprocessDialect::Lsl);
        store(&mut cache, &uri, &lsl);
        assert_eq!(cache.retained_entries(), 1);
        assert_eq!(cache.retained_fragments(), 4);

        assert!(cache.checkout(&uri, &lsl).is_some());
        assert_eq!(cache.stats().hits, 1);
        assert_eq!(cache.retained_entries(), 0);

        store(&mut cache, &uri, &lsl);
        let firestorm = environment(PreprocessDialect::Firestorm);
        assert!(cache.checkout(&uri, &firestorm).is_none());
        assert_eq!(cache.stats().environment_invalidations, 1);
        assert_eq!(cache.retained_entries(), 0);
        assert_eq!(cache.retained_fragments(), 0);

        store(&mut cache, &uri, &lsl);
        cache.close_root(&uri);
        assert_eq!(cache.retained_entries(), 0);
        assert_eq!(cache.retained_bytes(), 0);
        assert_eq!(cache.stats().dropped_on_close, 1);
        assert!(cache.checkout(&uri, &lsl).is_none());
    }

    #[test]
    fn entry_and_byte_budgets_drop_an_oversized_root() {
        let uri = Url::parse("file:///tmp/b.lsl").unwrap();
        let env = environment(PreprocessDialect::Lsl);
        let source = multi_item_source();
        let estimated = source.estimated_bytes();
        assert_eq!(source.item_count(), 4);

        let mut entry_bounded = IncrementalAstCache::default();
        entry_bounded.store_with_limits(
            &uri,
            env.clone(),
            Arc::clone(&source),
            AstReuseStats::default(),
            3,
            MAX_RETAINED_BYTES_PER_ROOT,
            MAX_RETAINED_BYTES_TOTAL,
        );
        assert_eq!(entry_bounded.retained_entries(), 0);

        let mut byte_bounded = IncrementalAstCache::default();
        byte_bounded.store_with_limits(
            &uri,
            env.clone(),
            Arc::clone(&source),
            AstReuseStats::default(),
            MAX_FRAGMENTS_PER_ROOT,
            estimated - 1,
            MAX_RETAINED_BYTES_TOTAL,
        );
        assert_eq!(byte_bounded.retained_entries(), 0);

        let mut accepted = IncrementalAstCache::default();
        accepted.store_with_limits(
            &uri,
            env,
            source,
            AstReuseStats::default(),
            MAX_FRAGMENTS_PER_ROOT,
            estimated,
            MAX_RETAINED_BYTES_TOTAL,
        );
        assert_eq!(accepted.retained_entries(), 1);
        assert_eq!(accepted.retained_fragments(), 4);
        assert_eq!(accepted.retained_bytes(), estimated);
    }

    #[test]
    fn global_budget_evicts_the_least_recently_used_root() {
        let a = Url::parse("file:///tmp/a.lsl").unwrap();
        let b = Url::parse("file:///tmp/b.lsl").unwrap();
        let env = environment(PreprocessDialect::Lsl);
        let estimated = multi_item_source().estimated_bytes();
        let mut cache = IncrementalAstCache::default();
        cache.store_with_limits(
            &a,
            env.clone(),
            multi_item_source(),
            AstReuseStats::default(),
            MAX_FRAGMENTS_PER_ROOT,
            MAX_RETAINED_BYTES_PER_ROOT,
            estimated + 1,
        );
        cache.store_with_limits(
            &b,
            env.clone(),
            multi_item_source(),
            AstReuseStats::default(),
            MAX_FRAGMENTS_PER_ROOT,
            MAX_RETAINED_BYTES_PER_ROOT,
            estimated + 1,
        );
        assert_eq!(cache.retained_entries(), 1);
        assert!(cache.stats().evictions >= 1);
        assert!(cache.checkout(&a, &env).is_none());
        assert!(cache.checkout(&b, &env).is_some());
    }

    #[test]
    fn replacing_a_root_entry_updates_retained_counters() {
        let uri = Url::parse("file:///tmp/replace.lsl").unwrap();
        let env = environment(PreprocessDialect::Lsl);
        let mut cache = IncrementalAstCache::default();
        cache.store(
            &uri,
            env.clone(),
            multi_item_source(),
            AstReuseStats::default(),
        );
        assert_eq!(cache.retained_fragments(), 4);
        cache.store(&uri, env, single_item_source(), AstReuseStats::default());
        assert_eq!(cache.retained_entries(), 1);
        assert_eq!(cache.retained_fragments(), 2);
        assert_eq!(cache.stats().stores, 2);
    }

    #[test]
    fn a_fully_falling_back_analysis_is_counted() {
        let uri = Url::parse("file:///tmp/c.lsl").unwrap();
        let env = environment(PreprocessDialect::Lsl);
        let mut cache = IncrementalAstCache::default();
        cache.store(&uri, env, multi_item_source(), AstReuseStats::default());
        assert_eq!(cache.stats().full_fallbacks, 1);
    }
}
