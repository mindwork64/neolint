//! Private parser-diagnostic separation for the engine dispatch.
//!
//! Parser findings are engine-local: Legacy semantic analysis must receive only
//! Legacy parser diagnostics and AST semantic analysis must receive only AST
//! parser diagnostics. Both analyzers accept `&[Diagnostic]`, so the compiler
//! cannot catch a swapped slice at those public boundaries. The private
//! [`LegacySyntax`] and [`AstSyntax`] newtypes and their narrow analyzer helpers
//! make such a swap a type error inside the engine.

use std::sync::Arc;

use crate::ast::reuse::{AstParseOutput, AstReuseStats, ReuseSource};
use crate::ast::{Ast, AstParseOptions};
use crate::diagnostic::resolve::PreparedDiagnostic;
use crate::diagnostic::Diagnostic;
use crate::lexer::Token;
use crate::target::{OsslAllowlist, TargetProfile};

/// Legacy parser diagnostics, only consumable by the Legacy semantic pass.
pub(crate) struct LegacySyntax(Vec<Diagnostic>);

/// AST parser diagnostics, only consumable by the AST semantic pass.
pub(crate) struct AstSyntax(Vec<Diagnostic>);

impl LegacySyntax {
    /// Run the frozen Legacy parser once over the shared token slice.
    pub(crate) fn parse(tokens: &[Token]) -> Self {
        Self(crate::parse_legacy(tokens))
    }

    /// Borrow the raw parser findings for display rendering.
    #[cfg(test)]
    pub(crate) fn as_slice(&self) -> &[Diagnostic] {
        &self.0
    }

    /// Consume the raw parser findings for display rendering.
    pub(crate) fn into_diagnostics(self) -> Vec<Diagnostic> {
        self.0
    }
}

impl AstSyntax {
    /// Run the independent AST parser once with the prepared-source gates.
    pub(crate) fn parse(tokens: &[Token], options: AstParseOptions) -> (Ast, Self) {
        let (ast, diagnostics) = crate::ast::parse_ast_with_options(tokens, options);
        (ast, Self(diagnostics))
    }

    /// Borrow the raw parser findings for cache-cleanliness checks.
    pub(crate) fn as_slice(&self) -> &[Diagnostic] {
        &self.0
    }

    /// Parse with cooperative cancellation and optional clean-fragment reuse.
    pub(crate) fn parse_cancellable_reusing(
        tokens: &[Token],
        source: &str,
        options: AstParseOptions,
        reuse: Option<&mut ReuseSource>,
        cancellation: &crate::cancellation::AnalysisCancellationToken,
    ) -> Option<AstParseRun> {
        let output: AstParseOutput = crate::ast::parse_ast_with_options_cancellable_reusing(
            tokens,
            source,
            reuse,
            options,
            cancellation,
        )?;
        Some(AstParseRun {
            ast: Arc::new(output.ast),
            syntax: Self(output.diagnostics),
            item_token_ranges: output.item_token_ranges,
            item_has_diagnostics: output.item_has_diagnostics,
            stats: output.stats,
        })
    }

    /// Consume the raw parser findings for display rendering.
    pub(crate) fn into_diagnostics(self) -> Vec<Diagnostic> {
        self.0
    }
}

/// One cancellable AST parse plus the metadata needed to retain fragments.
pub(crate) struct AstParseRun {
    /// Parsed syntax tree.
    pub(crate) ast: Arc<Ast>,
    /// AST parser diagnostics, consumable only by the AST semantic pass.
    pub(crate) syntax: AstSyntax,
    /// Half-open token ranges of `ast.items`.
    pub(crate) item_token_ranges: Vec<(usize, usize)>,
    /// Whether parsing each corresponding top-level item emitted a diagnostic.
    pub(crate) item_has_diagnostics: Vec<bool>,
    /// Reuse counters for this parse.
    pub(crate) stats: AstReuseStats,
}

#[cfg(test)]
impl LegacySyntax {
    /// Test-only sentinel stream for behavioral separation tests.
    pub(crate) fn from_diagnostics(diagnostics: Vec<Diagnostic>) -> Self {
        Self(diagnostics)
    }
}

#[cfg(test)]
impl AstSyntax {
    /// Test-only sentinel stream for behavioral separation tests.
    pub(crate) fn from_diagnostics(diagnostics: Vec<Diagnostic>) -> Self {
        Self(diagnostics)
    }
}

/// Run the Legacy semantic analyzer with its own parser findings.
pub(crate) fn analyze_legacy(tokens: &[Token], syntax: &LegacySyntax) -> Vec<Diagnostic> {
    crate::semantic::analyze_with_syntax_diagnostics(tokens, &syntax.0)
}

/// Run the AST semantic analyzer with its own parser findings and an explicit
/// environment-reliability flag.
#[cfg(test)]
pub(crate) fn analyze_ast(
    ast: &Ast,
    syntax: &AstSyntax,
    environment_reliable: bool,
    target: TargetProfile,
) -> Vec<Diagnostic> {
    crate::ast_semantic::analyze_ast_with_target(ast, &syntax.0, environment_reliable, target)
}

/// Run target-aware AST semantics with cooperative cancellation checkpoints.
pub(crate) fn analyze_ast_with_target_options_cancellable(
    ast: &Ast,
    syntax: &AstSyntax,
    environment_reliable: bool,
    target: TargetProfile,
    ossl_allowlist: &OsslAllowlist,
    allow_god_mode: bool,
    cancellation: &crate::cancellation::AnalysisCancellationToken,
) -> Option<Vec<PreparedDiagnostic>> {
    crate::ast_semantic::analyze_ast_prepared_with_target_options_and_god_mode_cancellable(
        ast,
        &syntax.0,
        environment_reliable,
        target,
        ossl_allowlist,
        allow_god_mode,
        cancellation,
    )
}

/// Run target-aware AST semantics with an explicit OSSL allowlist.
pub(crate) fn analyze_ast_with_target_options(
    ast: &Ast,
    syntax: &AstSyntax,
    environment_reliable: bool,
    target: TargetProfile,
    ossl_allowlist: &OsslAllowlist,
    allow_god_mode: bool,
) -> Vec<PreparedDiagnostic> {
    crate::ast_semantic::analyze_ast_prepared_with_target_options_and_god_mode(
        ast,
        &syntax.0,
        environment_reliable,
        target,
        ossl_allowlist,
        allow_god_mode,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No repository input currently makes cross-wiring observable for
    /// SEM001..=SEM023: both parsers honor the same suppression contract on
    /// suppression-relevant starts. The guarantee is therefore enforced by the
    /// private newtypes plus the two narrow helpers above (a swap is a type
    /// error), not by a discriminating fixture.
    #[test]
    fn corrected_slices_reproduce_both_semantic_streams_exactly() {
        let source =
            "integer g;\ninteger g;\ndefault { state_entry() { integer x = ; llSay(0); } }";
        let (tokens, lexical) = crate::lex(source);
        assert!(lexical.is_empty());

        let legacy_syntax = LegacySyntax::parse(&tokens);
        let expected_legacy =
            crate::semantic::analyze_with_syntax_diagnostics(&tokens, legacy_syntax.as_slice());
        let actual_legacy = analyze_legacy(&tokens, &legacy_syntax);
        assert_eq!(actual_legacy, expected_legacy);

        let (ast, ast_syntax) = AstSyntax::parse(&tokens, AstParseOptions::lsl());
        let expected_ast = crate::ast_semantic::analyze_ast(&ast, &ast_syntax.0);
        let actual_ast = analyze_ast(&ast, &ast_syntax, true, TargetProfile::default());
        assert_eq!(actual_ast, expected_ast);

        // The report is built from these two raw streams by the comparator.
        let report = crate::engine::compare_semantic_diagnostics(&actual_legacy, &actual_ast);
        assert_eq!(report.by_rule.len(), crate::engine::SEM_CODES.len());
    }

    /// Each semantic analyzer consumes only its own private parser-finding
    /// wrapper. A swapped wrapper is a type error; this test additionally pins
    /// the behavior by placing a sentinel diagnostic inside the call argument
    /// list, where suppression is observable.
    #[test]
    fn sentinel_syntax_streams_suppress_only_their_own_analyzer() {
        let source = "default { state_entry() { llSay(0); } }";
        let (tokens, lexical) = crate::lex(source);
        assert!(lexical.is_empty());
        let argument = tokens
            .iter()
            .find(|token| token.lexeme == "0")
            .expect("integer argument token");
        let sentinel = Diagnostic {
            code: "PAR999",
            severity: crate::diagnostic::Severity::Error,
            kind: crate::diagnostic::DiagnosticKind::Syntax,
            message: "sentinel".to_owned(),
            span: argument.span,
        };
        let has_sem002 = |diagnostics: &[Diagnostic]| {
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "SEM002")
        };

        let legacy_empty = LegacySyntax::from_diagnostics(Vec::new());
        assert!(has_sem002(&analyze_legacy(&tokens, &legacy_empty)));
        let legacy_sentinel = LegacySyntax::from_diagnostics(vec![sentinel.clone()]);
        assert!(!has_sem002(&analyze_legacy(&tokens, &legacy_sentinel)));

        let (ast, _) = AstSyntax::parse(&tokens, AstParseOptions::lsl());
        let ast_empty = AstSyntax::from_diagnostics(Vec::new());
        assert!(has_sem002(&analyze_ast(
            &ast,
            &ast_empty,
            true,
            TargetProfile::default()
        )));
        let ast_sentinel = AstSyntax::from_diagnostics(vec![sentinel]);
        assert!(!has_sem002(&analyze_ast(
            &ast,
            &ast_sentinel,
            true,
            TargetProfile::default()
        )));
    }
}
