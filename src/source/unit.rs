//! Opaque AnalysisUnit handle.
//!
//! A unit owns its original sources and either prepared mode (one
//! `PreparedSource`/`SourceMap` pair) or plain-LSL Legacy mode (neither).

use crate::ast::reuse::{AstReuseStats, ReuseSource};
use crate::ast::Ast;
use crate::cancellation::AnalysisCancellationToken;
use crate::config::LintConfig;
use crate::diagnostic::resolve::{LegacyDiagnostic, PreparedDiagnostic, RenderedDiagnostic};
use crate::diagnostic::{Diagnostic, Severity};
use crate::engine::compare::compare_semantic_diagnostics;
use crate::engine::wiring::{
    analyze_ast_with_target_options as analyze_ast_semantics,
    analyze_ast_with_target_options_cancellable as analyze_ast_semantics_cancellable,
    analyze_legacy as analyze_legacy_semantics, AstSyntax, LegacySyntax,
};
use crate::engine::{
    AnalysisEngine, DisplaySuppression, EngineAnalysisError, EngineAnalysisOptions,
    UnitEngineAnalysis,
};
use crate::preprocessor::PreparedSource;
use crate::semantic::analyze_with_syntax_diagnostics;
use crate::source::file::{AnalysisUnitId, SourceFileKind, SourceId};
use crate::source::manager::SourceManager;
use crate::source::map::SpanError;
use crate::target::{OsslAllowlist, TargetProfile};
use std::sync::Arc;

/// Internal cancellation outcome for background analysis.
#[derive(Debug)]
pub(crate) enum CancellableAnalysisError {
    Cancelled,
    Analysis(EngineAnalysisError),
}

impl From<EngineAnalysisError> for CancellableAnalysisError {
    fn from(error: EngineAnalysisError) -> Self {
        Self::Analysis(error)
    }
}

impl From<SpanError> for CancellableAnalysisError {
    fn from(error: SpanError) -> Self {
        Self::Analysis(EngineAnalysisError::Span(error))
    }
}

/// One independent analysis of a single root source.
#[derive(Debug)]
pub struct AnalysisUnit {
    id: AnalysisUnitId,
    manager: SourceManager,
    prepared: Option<PreparedSource>,
}

/// AST parse product shared by semantic analysis and the editor symbol index.
///
/// The `Arc<Ast>` is the exact tree the semantic pass consumed; the fragments
/// are clean top-level items that a later LSP analysis may reuse when their
/// prepared text and parser options are unchanged.
#[allow(dead_code)] // Consumed by the optional LSP analyzer and tests.
pub(crate) struct AstAnalysisProduct {
    pub(crate) ast: Arc<Ast>,
    pub(crate) source: Option<Arc<ReuseSource>>,
    pub(crate) stats: AstReuseStats,
}

/// Result of one cancellable configured analysis.
#[allow(dead_code)] // Consumed by the optional LSP analyzer and tests.
pub(crate) struct CancellableAnalysisOutput {
    pub(crate) analysis: UnitEngineAnalysis,
    pub(crate) ast: Option<AstAnalysisProduct>,
}

impl AnalysisUnit {
    pub(crate) fn new_legacy(id: AnalysisUnitId, manager: SourceManager) -> Self {
        Self {
            id,
            manager,
            prepared: None,
        }
    }

    pub(crate) fn new_prepared(
        id: AnalysisUnitId,
        manager: SourceManager,
        prepared: PreparedSource,
    ) -> Self {
        Self {
            id,
            manager,
            prepared: Some(prepared),
        }
    }

    /// Unit identity.
    pub fn id(&self) -> AnalysisUnitId {
        self.id
    }

    /// Original source manager for this unit.
    pub fn manager(&self) -> &SourceManager {
        &self.manager
    }

    /// Root source identity, without the Legacy-mode filter.
    pub fn root(&self) -> Option<SourceId> {
        self.manager.root()
    }

    /// Root source for the plain-LSL Legacy path.
    ///
    /// Returns `Some` only for a unit with no prepared pipeline and a root file
    /// that is not an include. This is the only source accepted by
    /// [`RenderedDiagnostic::from_legacy`](crate::diagnostic::resolve::RenderedDiagnostic::from_legacy).
    pub fn legacy_root(&self) -> Option<SourceId> {
        if self.prepared.is_some() {
            return None;
        }
        let root = self.manager.root()?;
        let file = self.manager.file(root)?;
        if file.kind() == SourceFileKind::Included {
            return None;
        }
        Some(root)
    }

    /// Prepared pipeline, if this unit uses it.
    pub fn prepared_source(&self) -> Option<&PreparedSource> {
        self.prepared.as_ref()
    }

    /// Source map, if this unit uses the prepared pipeline.
    pub fn source_map(&self) -> Option<&crate::source::map::SourceMap> {
        self.prepared.as_ref().map(PreparedSource::map)
    }

    /// Run the existing lexer/parser/semantic pipeline over this unit and
    /// resolve its diagnostics.
    ///
    /// Legacy units use the no-map path and keep frozen spans untouched.
    /// Prepared units bridge prepared spans through the prepared source and map.
    /// Preprocessor diagnostics, when present, are converted first.
    pub fn analyze(&self) -> Result<Vec<RenderedDiagnostic>, SpanError> {
        let suppression = DisplaySuppression::default();
        if let Some(prepared) = &self.prepared {
            return Ok(self
                .analyze_prepared(
                    prepared,
                    AnalysisEngine::Legacy,
                    false,
                    TargetProfile::default(),
                    &OsslAllowlist::default(),
                    false,
                    &suppression,
                )?
                .into_diagnostics());
        }
        let (rendered, _tokens) = self.analyze_plain(false, &suppression)?;
        Ok(rendered)
    }

    /// Run an engine-aware analysis with default options.
    ///
    /// `Ast` and `Compare` require a prepared source; a plain no-map unit is
    /// rejected before any analysis work, leaving the unit untouched.
    pub fn analyze_with_engine(
        &self,
        engine: AnalysisEngine,
    ) -> Result<UnitEngineAnalysis, EngineAnalysisError> {
        self.analyze_with_engine_options(engine, &EngineAnalysisOptions::default())
    }

    /// Run an engine-aware analysis with explicit options.
    pub fn analyze_with_engine_options(
        &self,
        engine: AnalysisEngine,
        options: &EngineAnalysisOptions,
    ) -> Result<UnitEngineAnalysis, EngineAnalysisError> {
        self.analyze_with_engine_options_suppressed(engine, options, &DisplaySuppression::default())
    }

    /// Run an engine-aware analysis with explicit options and display suppression.
    ///
    /// Suppressed diagnostics are dropped before the rendered-diagnostic cap is
    /// evaluated, so a disabled rule cannot cause the terminal `PRE039`
    /// overflow diagnostic merely by exceeding the cap. The frozen
    /// [`AnalysisUnit::analyze`] and [`AnalysisUnit::analyze_with_engine_options`]
    /// entry points apply no suppression and keep their existing cap behavior.
    pub fn analyze_with_engine_options_suppressed(
        &self,
        engine: AnalysisEngine,
        options: &EngineAnalysisOptions,
        suppression: &DisplaySuppression,
    ) -> Result<UnitEngineAnalysis, EngineAnalysisError> {
        self.analyze_with_target_options_suppressed(
            engine,
            options,
            TargetProfile::default(),
            &OsslAllowlist::default(),
            suppression,
        )
    }

    /// Run engine-aware analysis for an explicit platform/runtime profile.
    ///
    /// Existing APIs continue to select the default Second Life Mono profile.
    pub fn analyze_with_target_options_suppressed(
        &self,
        engine: AnalysisEngine,
        options: &EngineAnalysisOptions,
        target: TargetProfile,
        ossl_allowlist: &OsslAllowlist,
        suppression: &DisplaySuppression,
    ) -> Result<UnitEngineAnalysis, EngineAnalysisError> {
        self.analyze_with_target_options_suppressed_and_god_mode(
            engine,
            options,
            target,
            ossl_allowlist,
            false,
            suppression,
        )
    }

    /// Analyze this unit using the analysis-related settings in [LintConfig].
    ///
    /// The configured engine, target profile, OSSL allowlist, disabled rules,
    /// and severity overrides are applied while preserving the original source
    /// identities and related locations. Disabled rules are suppressed before
    /// the per-unit diagnostic cap is evaluated.
    ///
    /// Preprocessing settings (preprocess, dialect, and include_dir) are
    /// consumed when the unit is created; this method does not reprocess source.
    /// Use the appropriate AnalysisRun add method and
    /// [PreprocessSettings](crate::preprocessor::PreprocessSettings) when
    /// constructing the unit. Call [LintConfig::validate_target_settings]
    /// before analysis when using OSSL configuration.
    ///
    /// God Mode is disabled by default. Call
    /// [AnalysisUnit::analyze_with_target_options_suppressed_and_god_mode]
    /// when that explicit Second Life-only opt-in is required.
    pub fn analyze_with_config(
        &self,
        config: &LintConfig,
        options: &EngineAnalysisOptions,
    ) -> Result<UnitEngineAnalysis, EngineAnalysisError> {
        let suppression = config.display_suppression();
        let analysis = self.analyze_with_target_options_suppressed(
            config.engine(),
            options,
            config.target(),
            config.ossl_allowlist(),
            &suppression,
        )?;
        let (mut diagnostics, comparison, tokens) = analysis.into_parts();
        diagnostics.retain_mut(|rendered| config.apply_to_diagnostic(rendered.diagnostic_mut()));
        Ok(UnitEngineAnalysis::new(diagnostics, comparison, tokens))
    }

    /// Analyze a configured unit with cooperative cancellation for LSP work.
    #[allow(dead_code)] // Consumed by the optional LSP worker feature.
    pub(crate) fn analyze_with_config_cancellable(
        &self,
        config: &LintConfig,
        options: &EngineAnalysisOptions,
        cancellation: &AnalysisCancellationToken,
    ) -> Result<UnitEngineAnalysis, CancellableAnalysisError> {
        Ok(self
            .analyze_with_config_cancellable_inner(
                config,
                options,
                cancellation,
                None,
                false,
                false,
            )?
            .analysis)
    }

    /// Analyze with cooperative cancellation and return the AST parse product.
    ///
    /// The LSP uses the returned [`AstAnalysisProduct`] for editor indexing and
    /// to retain clean top-level fragments for the next revision. AST semantic
    /// analysis and the symbol index therefore consume one parse, not two.
    #[allow(dead_code)] // Consumed by the optional LSP worker feature.
    pub(crate) fn analyze_with_config_cancellable_with_ast(
        &self,
        config: &LintConfig,
        options: &EngineAnalysisOptions,
        cancellation: &AnalysisCancellationToken,
        reuse: Option<&mut ReuseSource>,
        retain_fragments: bool,
    ) -> Result<CancellableAnalysisOutput, CancellableAnalysisError> {
        self.analyze_with_config_cancellable_inner(
            config,
            options,
            cancellation,
            reuse,
            true,
            retain_fragments,
        )
    }

    fn analyze_with_config_cancellable_inner(
        &self,
        config: &LintConfig,
        options: &EngineAnalysisOptions,
        cancellation: &AnalysisCancellationToken,
        reuse: Option<&mut ReuseSource>,
        collect_ast: bool,
        retain_fragments: bool,
    ) -> Result<CancellableAnalysisOutput, CancellableAnalysisError> {
        if cancellation.is_cancelled() {
            return Err(CancellableAnalysisError::Cancelled);
        }
        let suppression = config.display_suppression();
        let (analysis, ast) = if let Some(prepared) = &self.prepared {
            self.analyze_prepared_controlled(
                prepared,
                config.engine(),
                options.collect_tokens,
                config.target(),
                config.ossl_allowlist(),
                false,
                &suppression,
                Some(cancellation),
                collect_ast,
                retain_fragments,
                reuse,
            )?
        } else {
            if config.engine().requires_prepared_source() {
                return Err(CancellableAnalysisError::Analysis(
                    EngineAnalysisError::PreparedSourceRequired { unit: self.id },
                ));
            }
            let (diagnostics, tokens) = self.analyze_plain(options.collect_tokens, &suppression)?;
            if cancellation.is_cancelled() {
                return Err(CancellableAnalysisError::Cancelled);
            }
            (UnitEngineAnalysis::new(diagnostics, None, tokens), None)
        };
        if cancellation.is_cancelled() {
            return Err(CancellableAnalysisError::Cancelled);
        }
        let (diagnostics, comparison, tokens) = analysis.into_parts();
        let mut configured = Vec::with_capacity(diagnostics.len());
        for mut rendered in diagnostics {
            if cancellation.is_cancelled() {
                return Err(CancellableAnalysisError::Cancelled);
            }
            if config.apply_to_diagnostic(rendered.diagnostic_mut()) {
                configured.push(rendered);
            }
        }
        Ok(CancellableAnalysisOutput {
            analysis: UnitEngineAnalysis::new(configured, comparison, tokens),
            ast,
        })
    }

    /// Run target-aware AST analysis with an explicit Second Life God Mode opt-in.
    /// This additive entry point preserves the existing `EngineAnalysisOptions` contract.
    pub fn analyze_with_target_options_suppressed_and_god_mode(
        &self,
        engine: AnalysisEngine,
        options: &EngineAnalysisOptions,
        target: TargetProfile,
        ossl_allowlist: &OsslAllowlist,
        allow_god_mode: bool,
        suppression: &DisplaySuppression,
    ) -> Result<UnitEngineAnalysis, EngineAnalysisError> {
        if let Some(prepared) = &self.prepared {
            return Ok(self.analyze_prepared(
                prepared,
                engine,
                options.collect_tokens,
                target,
                ossl_allowlist,
                allow_god_mode,
                suppression,
            )?);
        }
        if engine.requires_prepared_source() {
            return Err(EngineAnalysisError::PreparedSourceRequired { unit: self.id });
        }
        let (diagnostics, tokens) = self.analyze_plain(options.collect_tokens, suppression)?;
        Ok(UnitEngineAnalysis::new(diagnostics, None, tokens))
    }

    /// Plain no-map Legacy path, shared by `analyze` and the engine API.
    fn analyze_plain(
        &self,
        collect_tokens: bool,
        suppression: &DisplaySuppression,
    ) -> Result<(Vec<RenderedDiagnostic>, Vec<crate::lexer::Token>), SpanError> {
        let root = self.legacy_root().ok_or(SpanError::NotLegacyUnit)?;
        let text = self.manager.text(root).ok_or(SpanError::UnknownSourceId)?;
        let (tokens, lexical) = crate::lex(text);
        let syntax = crate::parse_legacy(&tokens);
        let semantic = analyze_with_syntax_diagnostics(&tokens, &syntax);
        let mut rendered = Vec::new();
        for diagnostic in lexical.into_iter().chain(syntax).chain(semantic) {
            let tagged = self.legacy_diagnostic(diagnostic)?;
            rendered.push(RenderedDiagnostic::from_legacy(tagged, self)?);
        }
        if !suppression.is_empty() {
            rendered.retain(|diagnostic| !suppression.is_suppressed(diagnostic.diagnostic().code));
        }
        let limit = crate::preprocessor::diagnostics::MAX_TOTAL_DIAGNOSTICS;
        if rendered.len() > limit {
            rendered.truncate(limit - 1);
            let index = crate::source::line_index::LineIndex::new(Arc::from(text));
            let position =
                index
                    .location(text.len())
                    .unwrap_or(crate::source::line_index::SourcePosition {
                        offset: text.len(),
                        line: 1,
                        column: 1,
                    });
            let diagnostic = Diagnostic {
                code: "PRE039",
                severity: crate::diagnostic::Severity::Error,
                kind: crate::diagnostic::DiagnosticKind::Syntax,
                message: format!("total diagnostic limit ({limit}) reached"),
                span: crate::diagnostic::Span {
                    start: text.len(),
                    end: text.len(),
                    line: position.line,
                    column: position.column,
                    end_line: position.line,
                    end_column: position.column,
                },
            };
            let tagged = self.legacy_diagnostic(diagnostic)?;
            rendered.push(RenderedDiagnostic::from_legacy(tagged, self)?);
        }
        let tokens = if collect_tokens { tokens } else { Vec::new() };
        Ok((rendered, tokens))
    }

    /// Prepared path, shared by `analyze` and the engine API.
    ///
    /// The prepared text is lexed exactly once and the same immutable token
    /// slice is handed to every parser/semantic stage. Parser diagnostics are
    /// kept engine-local through the private `LegacySyntax`/`AstSyntax`
    /// wrappers. The AST semantic stream is never appended to a Compare display
    /// stream; display keeps the frozen Legacy stream.
    #[allow(clippy::too_many_arguments)]
    fn analyze_prepared(
        &self,
        prepared: &PreparedSource,
        engine: AnalysisEngine,
        collect_tokens: bool,
        target: TargetProfile,
        ossl_allowlist: &OsslAllowlist,
        allow_god_mode: bool,
        suppression: &DisplaySuppression,
    ) -> Result<UnitEngineAnalysis, SpanError> {
        match self.analyze_prepared_controlled(
            prepared,
            engine,
            collect_tokens,
            target,
            ossl_allowlist,
            allow_god_mode,
            suppression,
            None,
            false,
            false,
            None,
        ) {
            Ok((result, _)) => Ok(result),
            Err(CancellableAnalysisError::Analysis(EngineAnalysisError::Span(error))) => Err(error),
            Err(CancellableAnalysisError::Cancelled) => {
                unreachable!("no cancellation token was supplied")
            }
            Err(CancellableAnalysisError::Analysis(
                EngineAnalysisError::PreparedSourceRequired { .. },
            )) => {
                unreachable!("prepared analysis does not require a plain-source error")
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn analyze_prepared_controlled(
        &self,
        prepared: &PreparedSource,
        engine: AnalysisEngine,
        collect_tokens: bool,
        target: TargetProfile,
        ossl_allowlist: &OsslAllowlist,
        allow_god_mode: bool,
        suppression: &DisplaySuppression,
        cancellation: Option<&AnalysisCancellationToken>,
        collect_ast: bool,
        retain_fragments: bool,
        reuse: Option<&mut ReuseSource>,
    ) -> Result<(UnitEngineAnalysis, Option<AstAnalysisProduct>), CancellableAnalysisError> {
        if cancellation.is_some_and(|token| token.is_cancelled()) {
            return Err(CancellableAnalysisError::Cancelled);
        }
        let mut rendered = Vec::new();
        for diagnostic in prepared.preprocess_diagnostics() {
            rendered.push(RenderedDiagnostic::from_preprocess(
                diagnostic.clone(),
                prepared,
            )?);
        }
        let text = prepared.text();
        let (tokens, lexical) = if let Some(cancellation) = cancellation {
            crate::lexer::lex_cancellable(text, cancellation)
                .ok_or(CancellableAnalysisError::Cancelled)?
        } else {
            crate::lex(text)
        };
        if cancellation.is_some_and(|token| token.is_cancelled()) {
            return Err(CancellableAnalysisError::Cancelled);
        }
        // Error-severity preprocessing may have dropped source before this text
        // was produced, and error-severity lexical diagnostics mean parts of it
        // were not tokenized. Either makes the Phase 7 read/use and reachability
        // rules fail closed. Informational/warning notices do not.
        let environment_reliable = !prepared
            .preprocess_diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Error)
            && !lexical
                .iter()
                .any(|diagnostic| diagnostic.severity == Severity::Error);
        let options = crate::ast::AstParseOptions::from_flags(
            prepared.switches_enabled(),
            prepared.lazy_lists_enabled(),
        );
        let shared_text = Arc::clone(prepared.shared_text());
        let mut comparison = None;
        let mut ast_product = None;
        let display: Vec<PreparedDiagnostic> = match engine {
            AnalysisEngine::Legacy => {
                let legacy_syntax = LegacySyntax::parse(&tokens);
                let legacy_semantic = analyze_legacy_semantics(&tokens, &legacy_syntax);
                let mut display: Vec<PreparedDiagnostic> = lexical
                    .into_iter()
                    .map(PreparedDiagnostic::from_diagnostic)
                    .collect();
                display.extend(
                    legacy_syntax
                        .into_diagnostics()
                        .into_iter()
                        .map(PreparedDiagnostic::from_diagnostic),
                );
                display.extend(
                    legacy_semantic
                        .into_iter()
                        .map(PreparedDiagnostic::from_diagnostic),
                );
                display
            }
            AnalysisEngine::Ast => {
                let (ast, _shared_text, ast_syntax, product) = Self::parse_ast_for_analysis(
                    &tokens,
                    text,
                    &shared_text,
                    options,
                    cancellation,
                    collect_ast,
                    retain_fragments,
                    reuse,
                )?;
                ast_product = product;
                let ast_semantic = if let Some(cancellation) = cancellation {
                    analyze_ast_semantics_cancellable(
                        &ast,
                        &ast_syntax,
                        environment_reliable,
                        target,
                        ossl_allowlist,
                        allow_god_mode,
                        cancellation,
                    )
                    .ok_or(CancellableAnalysisError::Cancelled)?
                } else {
                    analyze_ast_semantics(
                        &ast,
                        &ast_syntax,
                        environment_reliable,
                        target,
                        ossl_allowlist,
                        allow_god_mode,
                    )
                };
                if cancellation.is_some_and(|token| token.is_cancelled()) {
                    return Err(CancellableAnalysisError::Cancelled);
                }
                let mut display: Vec<PreparedDiagnostic> = lexical
                    .into_iter()
                    .map(PreparedDiagnostic::from_diagnostic)
                    .collect();
                display.extend(
                    ast_syntax
                        .into_diagnostics()
                        .into_iter()
                        .map(PreparedDiagnostic::from_diagnostic),
                );
                display.extend(ast_semantic);
                display
            }
            AnalysisEngine::Compare => {
                let legacy_syntax = LegacySyntax::parse(&tokens);
                let legacy_semantic = analyze_legacy_semantics(&tokens, &legacy_syntax);
                let (ast, _shared_text, ast_syntax, product) = Self::parse_ast_for_analysis(
                    &tokens,
                    text,
                    &shared_text,
                    options,
                    cancellation,
                    collect_ast,
                    retain_fragments,
                    reuse,
                )?;
                ast_product = product;
                let ast_semantic = if let Some(cancellation) = cancellation {
                    analyze_ast_semantics_cancellable(
                        &ast,
                        &ast_syntax,
                        environment_reliable,
                        target,
                        ossl_allowlist,
                        allow_god_mode,
                        cancellation,
                    )
                    .ok_or(CancellableAnalysisError::Cancelled)?
                } else {
                    analyze_ast_semantics(
                        &ast,
                        &ast_syntax,
                        environment_reliable,
                        target,
                        ossl_allowlist,
                        allow_god_mode,
                    )
                };
                if cancellation.is_some_and(|token| token.is_cancelled()) {
                    return Err(CancellableAnalysisError::Cancelled);
                }
                let ast_diagnostics: Vec<Diagnostic> = ast_semantic
                    .into_iter()
                    .map(PreparedDiagnostic::into_diagnostic)
                    .collect();
                comparison = Some(compare_semantic_diagnostics(
                    &legacy_semantic,
                    &ast_diagnostics,
                ));
                let mut display: Vec<PreparedDiagnostic> = lexical
                    .into_iter()
                    .map(PreparedDiagnostic::from_diagnostic)
                    .collect();
                display.extend(
                    legacy_syntax
                        .into_diagnostics()
                        .into_iter()
                        .map(PreparedDiagnostic::from_diagnostic),
                );
                display.extend(
                    legacy_semantic
                        .into_iter()
                        .map(PreparedDiagnostic::from_diagnostic),
                );
                display
            }
        };
        if cancellation.is_some_and(|token| token.is_cancelled()) {
            return Err(CancellableAnalysisError::Cancelled);
        }
        // Validate the prepared source once per unit: the check compares the whole
        // prepared buffer, so doing it per diagnostic made rendering quadratic in
        // the number of diagnostics.
        RenderedDiagnostic::validate(prepared)?;
        for diagnostic in display {
            if cancellation.is_some_and(|token| token.is_cancelled()) {
                return Err(CancellableAnalysisError::Cancelled);
            }
            rendered.push(RenderedDiagnostic::from_prepared_validated(
                diagnostic, prepared,
            )?);
        }
        if cancellation.is_some_and(|token| token.is_cancelled()) {
            return Err(CancellableAnalysisError::Cancelled);
        }
        if suppression.is_empty() {
            crate::preprocessor::diagnostics::cap_rendered(prepared, &mut rendered)?;
        } else {
            crate::preprocessor::diagnostics::cap_rendered_with(
                prepared,
                &mut rendered,
                |diagnostic| !suppression.is_suppressed(diagnostic.diagnostic().code),
            )?;
        }
        if cancellation.is_some_and(|token| token.is_cancelled()) {
            return Err(CancellableAnalysisError::Cancelled);
        }
        let tokens = if collect_tokens { tokens } else { Vec::new() };
        Ok((
            UnitEngineAnalysis::new(rendered, comparison, tokens),
            ast_product,
        ))
    }

    /// Parse the AST once for both semantic analysis and editor indexing.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn parse_ast_for_analysis(
        tokens: &[crate::lexer::Token],
        text: &str,
        shared_text: &Arc<str>,
        options: crate::ast::AstParseOptions,
        cancellation: Option<&AnalysisCancellationToken>,
        collect_ast: bool,
        retain_fragments: bool,
        reuse: Option<&mut ReuseSource>,
    ) -> Result<(Arc<Ast>, Arc<str>, AstSyntax, Option<AstAnalysisProduct>), CancellableAnalysisError>
    {
        if let Some(cancellation) = cancellation {
            let run =
                AstSyntax::parse_cancellable_reusing(tokens, text, options, reuse, cancellation)
                    .ok_or(CancellableAnalysisError::Cancelled)?;
            let product = if collect_ast {
                let source = retain_fragments.then(|| {
                    Arc::new(ReuseSource::from_parse(
                        Arc::clone(&run.ast),
                        Arc::clone(shared_text),
                        options,
                        run.syntax.as_slice(),
                        &run.item_token_ranges,
                        &run.item_has_diagnostics,
                        tokens,
                    ))
                });
                Some(AstAnalysisProduct {
                    ast: Arc::clone(&run.ast),
                    source,
                    stats: run.stats,
                })
            } else {
                None
            };
            Ok((run.ast, Arc::clone(shared_text), run.syntax, product))
        } else {
            let (ast, syntax) = AstSyntax::parse(tokens, options);
            Ok((Arc::new(ast), Arc::clone(shared_text), syntax, None))
        }
    }

    /// Tag a frozen legacy diagnostic with this unit.
    ///
    /// The returned value always carries this unit's id; callers cannot attach
    /// it to another unit. Prepared units return `NotLegacyUnit`.
    pub(crate) fn legacy_diagnostic(
        &self,
        diagnostic: Diagnostic,
    ) -> Result<LegacyDiagnostic, SpanError> {
        if self.legacy_root().is_none() {
            return Err(SpanError::NotLegacyUnit);
        }
        Ok(LegacyDiagnostic::new(diagnostic, self.id))
    }
}

#[cfg(test)]
mod engine_tests {
    use super::*;
    use crate::ast_semantic::analyze_ast as run_ast_semantic;
    use crate::pipeline::AnalysisRun;

    fn prepared_unit(source: &str) -> (AnalysisRun, usize) {
        let mut run = AnalysisRun::new().unwrap();
        let index = run.add_prepared_text("root.lsl", source).unwrap();
        (run, index)
    }

    #[test]
    fn cancellable_configured_analysis_returns_no_partial_result_when_cancelled() {
        let (run, index) = prepared_unit("default { state_entry() { integer value = 1; } }");
        let unit = run.unit(index).unwrap();
        let cancellation = AnalysisCancellationToken::new();
        cancellation.cancel();

        let result = unit.analyze_with_config_cancellable(
            &LintConfig::default(),
            &EngineAnalysisOptions::default(),
            &cancellation,
        );
        assert!(matches!(result, Err(CancellableAnalysisError::Cancelled)));
    }

    /// The AST engine display is exactly `lexical ++ ast_syntax ++ ast_semantic`,
    /// wired to the AST parser's own findings.
    #[test]
    fn ast_engine_display_matches_independently_wired_oracle() {
        let source =
            "integer g;\ninteger g;\ndefault { state_entry() { integer x = ; llSay(0); } }";
        let (run, index) = prepared_unit(source);
        let unit = run.unit(index).unwrap();
        let prepared = unit.prepared_source().unwrap();
        let analysis = unit.analyze_with_engine(AnalysisEngine::Ast).unwrap();

        let (tokens, lexical) = crate::lex(prepared.text());
        let (ast, ast_syntax) = crate::ast::parse_ast_with_options(
            &tokens,
            crate::ast::AstParseOptions::from_flags(
                prepared.switches_enabled(),
                prepared.lazy_lists_enabled(),
            ),
        );
        let ast_semantic = run_ast_semantic(&ast, &ast_syntax);
        let expected: Vec<Diagnostic> = lexical
            .into_iter()
            .chain(ast_syntax)
            .chain(ast_semantic)
            .collect();
        assert_eq!(analysis.diagnostics().len(), expected.len());
        for (rendered, expected) in analysis.diagnostics().iter().zip(expected.iter()) {
            assert_eq!(rendered.diagnostic(), expected);
            assert_eq!(rendered.source(), unit.root().unwrap());
        }
        assert!(analysis.comparison().is_none());
    }

    /// Compare reports exactly the comparator result over the two raw streams and
    /// displays only the Legacy stream.
    #[test]
    fn compare_engine_report_matches_raw_stream_oracle() {
        let source =
            "integer g;\ninteger g;\ndefault { state_entry() { integer x = ; llSay(0); } }";
        let (run, index) = prepared_unit(source);
        let unit = run.unit(index).unwrap();
        let prepared = unit.prepared_source().unwrap();
        let analysis = unit.analyze_with_engine(AnalysisEngine::Compare).unwrap();

        let (tokens, lexical) = crate::lex(prepared.text());
        let legacy_syntax = crate::parse_legacy(&tokens);
        let legacy_semantic =
            crate::semantic::analyze_with_syntax_diagnostics(&tokens, &legacy_syntax);
        let (ast, ast_syntax) = crate::ast::parse_ast_with_options(
            &tokens,
            crate::ast::AstParseOptions::from_flags(
                prepared.switches_enabled(),
                prepared.lazy_lists_enabled(),
            ),
        );
        let ast_semantic = run_ast_semantic(&ast, &ast_syntax);
        let oracle = compare_semantic_diagnostics(&legacy_semantic, &ast_semantic);
        assert_eq!(analysis.comparison(), Some(&oracle));

        let expected: Vec<Diagnostic> = lexical
            .into_iter()
            .chain(legacy_syntax)
            .chain(legacy_semantic)
            .collect();
        assert_eq!(analysis.diagnostics().len(), expected.len());
        for (rendered, expected) in analysis.diagnostics().iter().zip(expected.iter()) {
            assert_eq!(rendered.diagnostic(), expected);
        }
    }

    /// The refactored `analyze()` keeps the frozen Legacy diagnostic stream
    /// identical to `analyze_with_engine(Legacy)`.
    #[test]
    fn legacy_engine_display_is_unchanged_by_engine_refactor() {
        let source =
            "integer g;\ninteger g;\ndefault { state_entry() { integer x = ; llSay(0); } }";
        let (run, index) = prepared_unit(source);
        let unit = run.unit(index).unwrap();
        let plain = unit.analyze().unwrap();
        let legacy = unit.analyze_with_engine(AnalysisEngine::Legacy).unwrap();
        assert_eq!(plain.len(), legacy.diagnostics().len());
        for (plain, legacy) in plain.iter().zip(legacy.diagnostics().iter()) {
            assert_eq!(plain.diagnostic(), legacy.diagnostic());
            assert_eq!(plain.source(), legacy.source());
            assert_eq!(plain.related(), legacy.related());
        }
        assert!(legacy.comparison().is_none());
    }
}

#[cfg(test)]
mod autofix_tests {
    use super::*;
    use crate::fix::{apply_edits, FixSafety};
    use crate::pipeline::AnalysisRun;

    #[test]
    fn sem041_diagnostic_carries_a_safe_resolved_fix() {
        let source =
            "integer value = 0;\ndefault { state_entry() { if (value = 1) { llSay(0); } } }\n";
        let mut run = AnalysisRun::new().unwrap();
        let index = run.add_prepared_text("root.lsl", source).unwrap();
        let unit = run.unit(index).unwrap();
        let analysis = unit
            .analyze_with_config(&LintConfig::default(), &EngineAnalysisOptions::default())
            .unwrap();
        let diagnostic = analysis
            .diagnostics()
            .iter()
            .find(|diagnostic| diagnostic.diagnostic().code == "SEM041")
            .expect("SEM041 diagnostic");
        let fix = diagnostic
            .fixes()
            .iter()
            .find(|fix| fix.title == "Mark assignment as intentional")
            .expect("SEM041 fix");
        assert_eq!(fix.safety, FixSafety::Safe);
        assert_eq!(fix.edits.len(), 2);
        assert!(fix
            .edits
            .iter()
            .all(|edit| edit.span.start == edit.span.end));
        assert_eq!(fix.edits[0].source, unit.root().unwrap());
        let edits: Vec<_> = fix
            .edits
            .iter()
            .map(|edit| (edit.span, edit.replacement.as_str()))
            .collect();
        let updated = apply_edits(source, &edits).unwrap();
        assert!(updated.contains("if ((value = 1))"), "{updated}");
    }
}
