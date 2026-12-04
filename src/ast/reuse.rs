//! Conservative top-level AST fragment reuse for repeated analyses.
//!
//! The AST parser is whole-file and stateful at the top level only for a small
//! set of grammar facts (whether a state has started, whether the default state
//! was seen and whether a missing-default diagnostic was already emitted).
//! Parsing one top-level item does not otherwise depend on surrounding text.
//! This module therefore retains *clean* top-level items and lets a later parse
//! substitute an identical token run instead of parsing it again.
//!
//! A fragment is reusable only when:
//! - the exact prepared-source bytes between its first and last token are
//!   unchanged (not merely the tokens: interior whitespace/comments must match),
//!   so one byte delta relocates every nested span;
//! - its token count and the last token's end match that exact byte run, so the
//!   token sequence covering the run is identical (lexing is deterministic for
//!   identical bytes starting at a token boundary);
//! - the surrounding top-level context cannot change its diagnostics
//!   (a declaration is only reused before any state; a state only when the
//!   default-state rules that apply to it are unchanged);
//! - parsing that item emitted no parser diagnostics (including errors reported
//!   at a following token outside the item's AST span), so no diagnostic has to
//!   be replayed.
//!
//! Anything else is parsed by the full parser. Reuse never changes the
//! observable AST or diagnostic stream; it only skips work.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::diagnostic::{Diagnostic, Span};
use crate::lexer::{Token, TokenKind};

use super::ext::{LazyIndexExpression, SwitchArm, SwitchLabel, SwitchStatement};
use super::node::*;
use super::AstParseOptions;

/// Number of leading tokens used to bucket candidate fragments.
const BUCKET_TOKENS: usize = 2;

/// Upper bound on candidates sharing one bucket prefix. Larger buckets fall
/// back to the full parser so lookup work stays bounded.
const MAX_BUCKET_CANDIDATES: usize = 256;

/// Deterministic, test-visible reuse counters for one parse.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AstReuseStats {
    /// Top-level items taken from the reuse table.
    pub(crate) fragments_reused: usize,
    /// Top-level items parsed by the full parser.
    pub(crate) fragments_parsed: usize,
    /// Bytes covered by reused items.
    pub(crate) reused_bytes: usize,
    /// Bytes covered by parsed items.
    pub(crate) parsed_bytes: usize,
}

/// Result of one AST parse, including the metadata needed to build a new cache.
#[derive(Debug)]
pub(crate) struct AstParseOutput {
    /// Parsed syntax tree.
    pub(crate) ast: Ast,
    /// AST parser diagnostics.
    pub(crate) diagnostics: Vec<Diagnostic>,
    /// Half-open token ranges of `ast.items`, in source order.
    pub(crate) item_token_ranges: Vec<(usize, usize)>,
    /// Whether parsing each corresponding top-level item emitted a diagnostic.
    ///
    /// Parser diagnostics are not guaranteed to overlap the item's AST span:
    /// for example, a missing semicolon is reported at the next token, possibly
    /// on a later line. Keep this provenance instead of inferring cleanliness
    /// from diagnostic offsets.
    pub(crate) item_has_diagnostics: Vec<bool>,
    /// Reuse counters for this parse.
    pub(crate) stats: AstReuseStats,
}

/// How a reusable item interacts with the parser's top-level context flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FragmentClass {
    /// Global declaration or user function.
    Declaration,
    /// Non-default state.
    NonDefaultState,
    /// The `default` state.
    DefaultState,
}

/// One clean top-level item of a retained parse.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CachedItem {
    /// Index into `ReuseSource::ast.items`.
    item_index: usize,
    /// Item span in the retained prepared text.
    span: Span,
    /// Number of tokens in the item.
    token_count: usize,
    /// Bucket hash over the leading tokens.
    bucket_key: u64,
    /// Context sensitivity of the item.
    class: FragmentClass,
}

/// One retained prepared parse: exact text, AST and per-item match metadata.
///
/// The source text is retained once (not copied per fragment) and the AST is
/// retained once; a later parse moves only the items it actually reuses. This
/// keeps cache-update work proportional to item metadata instead of the full
/// syntax tree.
#[derive(Debug)]
pub(crate) struct ReuseSource {
    ast: Arc<Ast>,
    text: Arc<str>,
    options: AstParseOptions,
    items: Vec<CachedItem>,
    buckets: HashMap<u64, Vec<usize>>,
    #[allow(dead_code)] // Read by the optional LSP cache budgets and tests.
    estimated_bytes: usize,
}

impl ReuseSource {
    /// Build a reuse source from one completed parse.
    ///
    /// Items whose parse emitted any parser diagnostic are excluded, even when
    /// that diagnostic points beyond the item's AST span. Explicit error
    /// placeholders and items that reach end-of-file are also excluded.
    /// Context flags are enforced again by the parser at reuse time.
    pub(crate) fn from_parse(
        ast: Arc<Ast>,
        text: Arc<str>,
        options: AstParseOptions,
        diagnostics: &[Diagnostic],
        item_token_ranges: &[(usize, usize)],
        item_has_diagnostics: &[bool],
        tokens: &[Token],
    ) -> Self {
        let mut items = Vec::new();
        if item_token_ranges.len() == ast.items.len()
            && item_has_diagnostics.len() == ast.items.len()
        {
            for (item_index, ((item, &(token_start, token_end)), &has_diagnostics)) in ast
                .items
                .iter()
                .zip(item_token_ranges)
                .zip(item_has_diagnostics)
                .enumerate()
            {
                if has_diagnostics {
                    continue;
                }
                let class = match item {
                    TopLevel::Global(_) | TopLevel::Function(_) => FragmentClass::Declaration,
                    TopLevel::State(state) => {
                        if state.is_default {
                            FragmentClass::DefaultState
                        } else {
                            FragmentClass::NonDefaultState
                        }
                    }
                    TopLevel::Error(_) => continue,
                };
                let span = item_span(item);
                if span.start >= span.end || span.end >= text.len() {
                    continue;
                }
                if diagnostics.iter().any(|diagnostic| {
                    diagnostic.span.start <= span.end && diagnostic.span.end >= span.start
                }) {
                    continue;
                }
                if token_end <= token_start || token_end > tokens.len() {
                    continue;
                }
                if text.get(span.start..span.end).is_none()
                    || tokens[token_start].span.start != span.start
                    || tokens[token_end - 1].span.end != span.end
                {
                    continue;
                }
                let token_count = token_end - token_start;
                if token_count < BUCKET_TOKENS {
                    continue;
                }
                items.push(CachedItem {
                    item_index,
                    span,
                    token_count,
                    bucket_key: bucket_key(tokens, token_start),
                    class,
                });
            }
        }
        let mut buckets = HashMap::<u64, Vec<usize>>::new();
        for (index, item) in items.iter().enumerate() {
            buckets.entry(item.bucket_key).or_default().push(index);
        }
        let estimated_bytes = text
            .len()
            .saturating_mul(2)
            .saturating_add(tokens.len().saturating_mul(32))
            .saturating_add(items.len().saturating_mul(96))
            .saturating_add(256);
        Self {
            ast,
            text,
            options,
            items,
            buckets,
            estimated_bytes,
        }
    }

    /// Parser options this source was parsed with.
    pub(crate) fn options(&self) -> AstParseOptions {
        self.options
    }

    /// Retained clean top-level item count.
    #[allow(dead_code)] // Read by the optional LSP cache budgets and tests.
    pub(crate) fn item_count(&self) -> usize {
        self.items.len()
    }

    /// Rough retained-heap estimate for this source.
    ///
    /// Counts the retained prepared text twice (text plus AST-owned
    /// identifier/literal strings), a per-token AST allowance, per-item match
    /// metadata and a fixed allowance. It excludes allocator fragmentation,
    /// `Vec`/`HashMap` slack and shared `Arc` headers, so it is an estimate.
    #[allow(dead_code)] // Read by the optional LSP cache budgets and tests.
    pub(crate) fn estimated_bytes(&self) -> usize {
        self.estimated_bytes
    }

    /// Try to reuse one top-level item starting at `index` in a current parse.
    ///
    /// On success the item is *moved* out of the retained tree and relocated,
    /// so reuse allocates nothing for unchanged syntax. Returns the relocated
    /// item, the number of consumed tokens and its context class. The match is
    /// verified against the exact retained source bytes, the item token count
    /// and the token boundaries at both ends of the byte run.
    ///
    /// Moving requires unique ownership of the retained AST. If the caller
    /// still shares it, reuse is declined and the full parser runs.
    pub(crate) fn match_at(
        &mut self,
        tokens: &[Token],
        index: usize,
        source: &str,
        states_started: bool,
        default_state_seen: bool,
    ) -> Option<(TopLevel, usize, FragmentClass)> {
        if index >= tokens.len() {
            return None;
        }
        let non_eof = if tokens
            .last()
            .is_some_and(|token| token.kind == TokenKind::Eof)
        {
            tokens.len().saturating_sub(1)
        } else {
            tokens.len()
        };
        let available = non_eof.saturating_sub(index);
        if available < BUCKET_TOKENS {
            return None;
        }
        let bucket = bucket_key(tokens, index);
        let candidates = self.buckets.get(&bucket)?;
        if candidates.len() > MAX_BUCKET_CANDIDATES {
            return None;
        }
        for &candidate in candidates {
            let item = self.items[candidate];
            if item.token_count > available {
                continue;
            }
            match item.class {
                FragmentClass::Declaration if states_started => continue,
                FragmentClass::NonDefaultState if !default_state_seen => continue,
                FragmentClass::DefaultState if default_state_seen => continue,
                _ => {}
            }
            let start = tokens[index].span.start;
            let Some(retained_text) = self.text.get(item.span.start..item.span.end) else {
                continue;
            };
            let Some(end) = start.checked_add(retained_text.len()) else {
                continue;
            };
            if source.get(start..end) != Some(retained_text) {
                continue;
            }
            let last = index + item.token_count - 1;
            if tokens[last].span.end != end {
                continue;
            }
            if tokens
                .get(index + item.token_count)
                .is_some_and(|next| next.kind != TokenKind::Eof && next.span.start < end)
            {
                continue;
            }
            let new_start = tokens[index].span;
            let byte_delta = (start as isize) - (item.span.start as isize);
            let line_delta = (new_start.line as isize) - (item.span.line as isize);
            let column_delta = (new_start.column as isize) - (item.span.column as isize);
            let ast = Arc::get_mut(&mut self.ast)?;
            // A source is single-use: an item that was already moved out is
            // left as an error placeholder and must never be returned again.
            if matches!(ast.items[item.item_index], TopLevel::Error(_)) {
                continue;
            }
            let mut reused = std::mem::replace(
                &mut ast.items[item.item_index],
                TopLevel::Error(ErrorNode {
                    span: item.span,
                    code: None,
                }),
            );
            let unchanged_position = byte_delta == 0 && line_delta == 0 && column_delta == 0;
            if unchanged_position {
                // The item has not moved: every retained span is already valid
                // in the new prepared buffer.
                return Some((reused, item.token_count, item.class));
            }
            let shift = SpanShift {
                byte_delta,
                line_delta,
                column_delta,
                first_line: item.span.line,
            };
            if relocate_top_level(&mut reused, &shift) {
                return Some((reused, item.token_count, item.class));
            }
        }
        None
    }
}

fn bucket_key(tokens: &[Token], index: usize) -> u64 {
    let mut hasher = DefaultHasher::new();
    for token in &tokens[index..index + BUCKET_TOKENS] {
        (token.kind as u8).hash(&mut hasher);
        token.lexeme.hash(&mut hasher);
    }
    hasher.finish()
}

fn item_span(item: &TopLevel) -> Span {
    match item {
        TopLevel::Global(global) => global.span,
        TopLevel::Function(function) => function.span,
        TopLevel::State(state) => state.span,
        TopLevel::Error(error) => error.span,
    }
}

struct SpanShift {
    byte_delta: isize,
    line_delta: isize,
    column_delta: isize,
    first_line: usize,
}

impl SpanShift {
    fn value(&self, value: usize, delta: isize) -> Option<usize> {
        value.checked_add_signed(delta)
    }

    fn span(&self, span: &mut Span) -> bool {
        let Some(start) = self.value(span.start, self.byte_delta) else {
            return false;
        };
        let Some(end) = self.value(span.end, self.byte_delta) else {
            return false;
        };
        let start_first_line = span.line == self.first_line;
        let end_first_line = span.end_line == self.first_line;
        let Some(line) = self.value(span.line, self.line_delta) else {
            return false;
        };
        let Some(end_line) = self.value(span.end_line, self.line_delta) else {
            return false;
        };
        let column = if start_first_line {
            let Some(column) = self.value(span.column, self.column_delta) else {
                return false;
            };
            column
        } else {
            span.column
        };
        let end_column = if end_first_line {
            let Some(end_column) = self.value(span.end_column, self.column_delta) else {
                return false;
            };
            end_column
        } else {
            span.end_column
        };
        span.start = start;
        span.end = end;
        span.line = line;
        span.end_line = end_line;
        span.column = column;
        span.end_column = end_column;
        true
    }
}

fn relocate_top_level(item: &mut TopLevel, shift: &SpanShift) -> bool {
    match item {
        TopLevel::Global(global) => {
            shift.span(&mut global.span)
                && shift.span(&mut global.ty.span)
                && global
                    .declarators
                    .iter_mut()
                    .all(|declarator| relocate_declarator(declarator, shift))
        }
        TopLevel::Function(function) => relocate_function(function, shift),
        TopLevel::State(state) => relocate_state(state, shift),
        TopLevel::Error(error) => shift.span(&mut error.span),
    }
}

fn relocate_declarator(declarator: &mut VariableDeclarator, shift: &SpanShift) -> bool {
    let mut ok = shift.span(&mut declarator.span) && shift.span(&mut declarator.name_span);
    if let Some(error) = &mut declarator.name_error {
        ok &= shift.span(&mut error.span);
    }
    if let Some(initializer) = &mut declarator.initializer {
        ok &= relocate_expression(initializer, shift);
    }
    if let Some(error) = &mut declarator.initializer_error {
        ok &= shift.span(&mut error.span);
    }
    ok
}

fn relocate_function(function: &mut FunctionDeclaration, shift: &SpanShift) -> bool {
    let mut ok = shift.span(&mut function.span) && shift.span(&mut function.name_span);
    if let Some(ty) = &mut function.return_type {
        ok &= shift.span(&mut ty.span);
    }
    for parameter in &mut function.parameters {
        ok &= relocate_parameter(parameter, shift);
    }
    if let Some(body) = &mut function.body {
        ok &= relocate_block(body, shift);
    }
    ok
}

fn relocate_parameter(parameter: &mut Parameter, shift: &SpanShift) -> bool {
    shift.span(&mut parameter.span)
        && shift.span(&mut parameter.ty.span)
        && shift.span(&mut parameter.name_span)
}

fn relocate_state(state: &mut StateDeclaration, shift: &SpanShift) -> bool {
    let mut ok = shift.span(&mut state.span) && shift.span(&mut state.name_span);
    for event in &mut state.events {
        ok &= shift.span(&mut event.span) && shift.span(&mut event.name_span);
        for parameter in &mut event.parameters {
            ok &= relocate_parameter(parameter, shift);
        }
        for reference in &mut event.recovered_parameter_references {
            ok &= relocate_expression(reference, shift);
        }
        if let Some(body) = &mut event.body {
            ok &= relocate_block(body, shift);
        }
    }
    ok
}

fn relocate_block(block: &mut Block, shift: &SpanShift) -> bool {
    shift.span(&mut block.span)
        && block
            .statements
            .iter_mut()
            .all(|statement| relocate_statement(statement, shift))
}

fn relocate_statement(statement: &mut Statement, shift: &SpanShift) -> bool {
    if !shift.span(&mut statement.span) {
        return false;
    }
    match &mut statement.kind {
        StatementKind::Empty => true,
        StatementKind::Break(item) => shift.span(&mut item.span),
        StatementKind::Block(block) => relocate_block(block, shift),
        StatementKind::Local(local) => {
            shift.span(&mut local.span)
                && shift.span(&mut local.ty.span)
                && local
                    .declarators
                    .iter_mut()
                    .all(|declarator| relocate_declarator(declarator, shift))
        }
        StatementKind::If(item) => {
            shift.span(&mut item.span)
                && relocate_expression(&mut item.condition, shift)
                && relocate_statement(&mut item.then_branch, shift)
                && item
                    .else_branch
                    .as_deref_mut()
                    .map_or(true, |branch| relocate_statement(branch, shift))
        }
        StatementKind::For(item) => {
            shift.span(&mut item.span)
                && item
                    .initializer
                    .iter_mut()
                    .all(|expression| relocate_expression(expression, shift))
                && relocate_expression(&mut item.condition, shift)
                && item
                    .increment
                    .iter_mut()
                    .all(|expression| relocate_expression(expression, shift))
                && relocate_statement(&mut item.body, shift)
        }
        StatementKind::While(item) => {
            shift.span(&mut item.span)
                && relocate_expression(&mut item.condition, shift)
                && relocate_statement(&mut item.body, shift)
        }
        StatementKind::DoWhile(item) => {
            shift.span(&mut item.span)
                && relocate_statement(&mut item.body, shift)
                && relocate_expression(&mut item.condition, shift)
        }
        StatementKind::Return(item) => {
            let mut ok = shift.span(&mut item.span) && shift.span(&mut item.keyword_span);
            if let Some(value) = &mut item.value {
                ok &= relocate_expression(value, shift);
            }
            for recovered in &mut item.recovered_labels {
                ok &= relocate_label(&mut recovered.label, shift);
                for span in &mut recovered.scope_path {
                    ok &= shift.span(span);
                }
            }
            for recovered in &mut item.recovered_jumps {
                ok &= relocate_jump(&mut recovered.jump, shift);
                for span in &mut recovered.scope_path {
                    ok &= shift.span(span);
                }
            }
            ok
        }
        StatementKind::Jump(item) => shift.span(&mut item.span) && shift.span(&mut item.label_span),
        StatementKind::StateChange(item) => {
            shift.span(&mut item.span) && shift.span(&mut item.state_span)
        }
        StatementKind::Label(item) => shift.span(&mut item.span) && shift.span(&mut item.name_span),
        StatementKind::Expression(item) => {
            shift.span(&mut item.span) && relocate_expression(&mut item.expression, shift)
        }
        StatementKind::Switch(item) => relocate_switch(item, shift),
        StatementKind::Error(error) => shift.span(&mut error.span),
    }
}

fn relocate_label(label: &mut LabelStatement, shift: &SpanShift) -> bool {
    shift.span(&mut label.span) && shift.span(&mut label.name_span)
}

fn relocate_jump(jump: &mut JumpStatement, shift: &SpanShift) -> bool {
    shift.span(&mut jump.span) && shift.span(&mut jump.label_span)
}

fn relocate_switch(statement: &mut SwitchStatement, shift: &SpanShift) -> bool {
    let mut ok =
        shift.span(&mut statement.span) && relocate_expression(&mut statement.condition, shift);
    for arm in &mut statement.arms {
        ok &= relocate_switch_arm(arm, shift);
    }
    ok
}

fn relocate_switch_arm(arm: &mut SwitchArm, shift: &SpanShift) -> bool {
    let mut ok = shift.span(&mut arm.span);
    match &mut arm.label {
        SwitchLabel::Case(expression) => ok &= relocate_expression(expression, shift),
        SwitchLabel::Default => {}
        SwitchLabel::Error(error) => ok &= shift.span(&mut error.span),
    }
    ok && arm
        .statements
        .iter_mut()
        .all(|statement| relocate_statement(statement, shift))
}

fn relocate_expression(expression: &mut Expression, shift: &SpanShift) -> bool {
    if !shift.span(&mut expression.span) {
        return false;
    }
    match &mut expression.kind {
        ExpressionKind::Identifier(item) => shift.span(&mut item.span),
        ExpressionKind::Integer(item) => shift.span(&mut item.span),
        ExpressionKind::Float(item) => shift.span(&mut item.span),
        ExpressionKind::String(item) => shift.span(&mut item.span),
        ExpressionKind::Parenthesized(inner) => relocate_expression(inner, shift),
        ExpressionKind::List(item) => {
            shift.span(&mut item.span)
                && item
                    .elements
                    .iter_mut()
                    .all(|element| relocate_expression(element, shift))
        }
        ExpressionKind::Vector(item) => {
            shift.span(&mut item.span)
                && item
                    .components
                    .iter_mut()
                    .all(|component| relocate_expression(component, shift))
        }
        ExpressionKind::Rotation(item) => {
            shift.span(&mut item.span)
                && item
                    .components
                    .iter_mut()
                    .all(|component| relocate_expression(component, shift))
        }
        ExpressionKind::Call(item) => {
            shift.span(&mut item.span)
                && relocate_expression(&mut item.callee, shift)
                && shift.span(&mut item.open_paren_span)
                && shift.span(&mut item.close_paren_span)
                && item
                    .arguments
                    .iter_mut()
                    .all(|argument| relocate_expression(argument, shift))
        }
        ExpressionKind::Component(item) => {
            shift.span(&mut item.span)
                && relocate_expression(&mut item.base, shift)
                && shift.span(&mut item.component_span)
        }
        ExpressionKind::Unary(item) => {
            shift.span(&mut item.span)
                && shift.span(&mut item.operator_span)
                && relocate_expression(&mut item.operand, shift)
        }
        ExpressionKind::Binary(item) => {
            shift.span(&mut item.span)
                && shift.span(&mut item.operator_span)
                && relocate_expression(&mut item.left, shift)
                && relocate_expression(&mut item.right, shift)
        }
        ExpressionKind::Assignment(item) => {
            shift.span(&mut item.span)
                && shift.span(&mut item.operator_span)
                && relocate_expression(&mut item.target, shift)
                && relocate_expression(&mut item.value, shift)
        }
        ExpressionKind::Cast(item) => {
            shift.span(&mut item.span)
                && shift.span(&mut item.ty.span)
                && relocate_expression(&mut item.operand, shift)
        }
        ExpressionKind::Increment(item) => {
            shift.span(&mut item.span)
                && shift.span(&mut item.operator_span)
                && relocate_expression(&mut item.operand, shift)
        }
        ExpressionKind::LazyIndex(item) => relocate_lazy_index(item, shift),
        ExpressionKind::Error(error) => shift.span(&mut error.span),
    }
}

fn relocate_lazy_index(expression: &mut LazyIndexExpression, shift: &SpanShift) -> bool {
    shift.span(&mut expression.span)
        && relocate_expression(&mut expression.base, shift)
        && expression
            .indices
            .iter_mut()
            .all(|index| relocate_expression(index, shift))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancellation::AnalysisCancellationToken;

    fn lex(source: &str) -> Vec<Token> {
        let (tokens, lexical) = crate::lex(source);
        assert!(
            lexical.is_empty(),
            "unexpected lexical diagnostics: {lexical:?}"
        );
        tokens
    }

    fn parse_with_reuse(
        source: &str,
        options: AstParseOptions,
        reuse: Option<&mut ReuseSource>,
    ) -> AstParseOutput {
        let tokens = lex(source);
        crate::ast::parse_ast_with_options_cancellable_reusing(
            &tokens,
            source,
            reuse,
            options,
            &AnalysisCancellationToken::new(),
        )
        .expect("parse was not cancelled")
    }

    fn parse_full(source: &str, options: AstParseOptions) -> (Ast, Vec<Diagnostic>) {
        let tokens = lex(source);
        crate::ast::parse_ast_with_options(&tokens, options)
    }

    fn reuse_source(source: &str, options: AstParseOptions) -> ReuseSource {
        let tokens = lex(source);
        let output = parse_with_reuse(source, options, None);
        let text: Arc<str> = Arc::from(source);
        ReuseSource::from_parse(
            Arc::new(output.ast),
            text,
            options,
            &output.diagnostics,
            &output.item_token_ranges,
            &output.item_has_diagnostics,
            &tokens,
        )
    }

    fn assert_incremental_matches_full(
        source: &str,
        options: AstParseOptions,
        reuse: Option<&mut ReuseSource>,
    ) -> AstParseOutput {
        let incremental = parse_with_reuse(source, options, reuse);
        let (full_ast, full_diagnostics) = parse_full(source, options);
        assert_eq!(incremental.ast, full_ast, "AST differs for:\n{source}");
        assert_eq!(
            incremental.diagnostics, full_diagnostics,
            "diagnostics differ for:\n{source}"
        );
        incremental
    }

    const SOURCE: &str = "integer counter;\nstring label = \"count\";\n\ninteger bump(integer value) { return value + counter; }\n\nfloat scale(float factor) { return factor * 2.0; }\n\ndefault {\n    state_entry() {\n        counter = bump(1);\n        llSetText(label, <1.0, 1.0, 1.0>, 1.0);\n    }\n}\n";

    #[test]
    fn reuses_clean_top_level_items_when_one_function_changes() {
        let options = AstParseOptions::lsl();
        let mut table = reuse_source(SOURCE, options);
        assert!(table.item_count() >= 3, "expected reusable items");

        let edited = SOURCE.replace("counter = bump(1);", "counter = bump(counter + 1);");
        let output = assert_incremental_matches_full(&edited, options, Some(&mut table));
        assert!(
            output.stats.fragments_reused >= 2,
            "unrelated declarations/functions should be reused: {:?}",
            output.stats
        );
        assert!(output.stats.fragments_parsed >= 1);
    }

    #[test]
    fn relocates_reused_spans_when_lines_are_inserted_before_them() {
        let options = AstParseOptions::lsl();
        let mut table = reuse_source(SOURCE, options);
        let shifted = format!("// banner\n// second line\n\n{SOURCE}");
        let output = assert_incremental_matches_full(&shifted, options, Some(&mut table));
        assert_eq!(output.stats.fragments_reused, 5);
        assert_eq!(output.stats.fragments_parsed, 0);
    }

    #[test]
    fn relocates_reused_spans_when_text_is_inserted_on_the_first_line() {
        let options = AstParseOptions::lsl();
        let mut table = reuse_source(SOURCE, options);
        let shifted = format!("integer prefix; {SOURCE}");
        let output = assert_incremental_matches_full(&shifted, options, Some(&mut table));
        assert!(output.stats.fragments_reused >= 1);
    }

    #[test]
    fn interior_whitespace_change_declines_reuse_but_matches_full_parse() {
        let options = AstParseOptions::lsl();
        let mut table = reuse_source(SOURCE, options);
        let edited = SOURCE.replace("value + counter", "value  +  counter");
        assert_incremental_matches_full(&edited, options, Some(&mut table));
    }

    #[test]
    fn parser_option_change_refuses_every_fragment() {
        let source = "integer g;\n\ndefault { state_entry() { integer value = 1; switch(value) { case 1: value = 2; } } }";
        let switches = AstParseOptions::lsl().with_switches_enabled(true);
        let mut table = reuse_source(source, switches);
        let output =
            assert_incremental_matches_full(source, AstParseOptions::lsl(), Some(&mut table));
        assert_eq!(output.stats.fragments_reused, 0);
    }

    #[test]
    fn malformed_and_eof_edits_match_full_parse() {
        let options = AstParseOptions::lsl();
        let valid = "integer g;\n\ndefault { state_entry() { integer value = 1; llSay(0); } }\n";
        let mut table = reuse_source(valid, options);
        for malformed in [
            "integer g;\n\ndefault { state_entry() { integer value = ; llSay(0); } }\n",
            "integer g;\n\ndefault { state_entry() { integer value = 1; llSay(0); }\n",
            "integer g;\n\ndefault { state_entry() { integer value = 1; llSay(0); } }",
            "integer g;\ninteger h\n",
        ] {
            assert_incremental_matches_full(malformed, options, Some(&mut table));
        }
    }

    #[test]
    fn does_not_reuse_item_when_its_diagnostic_is_reported_after_its_span() {
        let options = AstParseOptions::lsl();
        let original = "integer g;\ninteger h\ninteger j = 1;\n\ndefault { state_entry() {} }\n";
        let mut table = reuse_source(original, options);
        let malformed_start = original.find("integer h").unwrap();
        assert!(
            table
                .items
                .iter()
                .all(|item| item.span.start != malformed_start),
            "the declaration missing its semicolon must not enter the reuse table"
        );

        let edited = original.replace("j = 1", "j = 2");
        let output = assert_incremental_matches_full(&edited, options, Some(&mut table));
        assert!(output.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "PAR007"
                && diagnostic.message == "expected ';' after global declaration"
        }));
    }

    #[test]
    fn declarations_after_a_state_are_not_reused_across_context_changes() {
        let options = AstParseOptions::lsl();
        let source = "default { state_entry() {} }\ninteger late;\n";
        let mut table = reuse_source(source, options);
        let output = assert_incremental_matches_full(source, options, Some(&mut table));
        assert_eq!(output.stats.fragments_reused, 1, "only the state is clean");
    }

    #[test]
    fn duplicate_items_reuse_the_first_exact_match() {
        let options = AstParseOptions::lsl();
        let source = "integer helper(integer value) { return value + 1; }\ninteger helper_2(integer value) { return value + 1; }\n\ndefault { state_entry() {} }\n";
        let mut table = reuse_source(source, options);
        let shifted = format!("\n\n{source}");
        let output = assert_incremental_matches_full(&shifted, options, Some(&mut table));
        assert_eq!(output.stats.fragments_reused, 3);
    }
}
