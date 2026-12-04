//! Rule-provided fixes and their safety classification.
//!
//! A [`PreparedFix`] is produced by a diagnostic rule while it runs over the
//! prepared AST. It carries spans in prepared-buffer coordinates and never
//! contains LSP URIs, document versions or filesystem paths. The analysis unit
//! resolves each edit through the [`SourceMap`](crate::source::SourceMap)
//! direct-mapping check and produces a [`Fix`] in original-source coordinates.
//!
//! Adapters (LSP and CLI) only consume [`Fix`] values classified as
//! [`FixSafety::Safe`]. A fix is atomic: if any edit cannot be mapped directly
//! and unambiguously, the whole fix is discarded. Fixes never change the
//! diagnostic stream.
//!
//! # Conflict rules
//!
//! An edit set is rejected when:
//! - it is empty;
//! - a range is inverted or outside the source;
//! - two non-empty ranges overlap;
//! - two zero-width insertions address the same offset;
//! - an insertion falls inside a replaced range (including its start).
//!
//! Edits are applied against one immutable snapshot in descending start-offset
//! order, so earlier replacements never shift later ranges.

use crate::diagnostic::Span;
use crate::source::SourceId;

/// How safe it is to apply a fix automatically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixSafety {
    /// The transformation is provably behavior-preserving and may be offered
    /// as a quick fix and applied by the CLI.
    Safe,
    /// The transformation needs human review and must not be applied
    /// automatically.
    ReviewRequired,
    /// The transformation is unsafe and must not be offered or applied.
    Unsafe,
}

/// One replacement in original-source coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixEdit {
    /// Original source file the edit applies to.
    pub source: SourceId,
    /// Original-coordinate byte range. `start == end` is an insertion.
    pub span: Span,
    /// Exact UTF-8 replacement text.
    pub replacement: String,
}

/// A validated rule-provided fix in original-source coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fix {
    /// Human-readable action title.
    pub title: String,
    /// Safety classification.
    pub safety: FixSafety,
    /// Atomic edit group. At least one edit is required.
    pub edits: Vec<FixEdit>,
}

/// One replacement in prepared-buffer coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedFixEdit {
    /// Prepared-coordinate byte range. `start == end` is an insertion.
    pub span: Span,
    /// Exact UTF-8 replacement text.
    pub replacement: String,
}

/// A rule-provided fix before source-map resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedFix {
    /// Human-readable action title.
    pub title: String,
    /// Safety classification.
    pub safety: FixSafety,
    /// Atomic edit group in prepared coordinates.
    pub edits: Vec<PreparedFixEdit>,
    /// Optional prepared range that must map directly to one source file.
    ///
    /// Insertion-only fixes use this to prove that the region they surround
    /// (for example a complete assignment expression) is not macro-expanded or
    /// generated text.
    pub range: Option<Span>,
}

impl PreparedFix {
    /// Construct a prepared fix.
    pub fn new(title: impl Into<String>, safety: FixSafety, edits: Vec<PreparedFixEdit>) -> Self {
        Self {
            title: title.into(),
            safety,
            edits,
            range: None,
        }
    }

    /// Require the whole `range` to be a direct one-to-one source copy.
    pub fn with_range(mut self, range: Span) -> Self {
        self.range = Some(range);
        self
    }

    /// Construct a fix that inserts text at a zero-width span.
    pub fn insert(span: Span, replacement: impl Into<String>) -> PreparedFixEdit {
        PreparedFixEdit {
            span: Span {
                start: span.start,
                end: span.start,
                line: span.line,
                column: span.column,
                end_line: span.line,
                end_column: span.column,
            },
            replacement: replacement.into(),
        }
    }
}

/// Why an edit set was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditValidationError {
    /// No edits.
    Empty,
    /// A range is inverted.
    InvertedRange,
    /// A range or insertion point is outside the source.
    OutOfBounds,
    /// A range boundary is not a UTF-8 character boundary.
    NotCharBoundary,
    /// Two edits overlap or have an ambiguous order.
    Conflict,
    /// Edits from one fix target different source files.
    MixedSources,
}

/// Validate that the edits of one fix are structurally sound and conflict-free.
///
/// This check does not need source text. Callers that apply edits additionally
/// use [`apply_edits`], which also verifies byte boundaries and the snapshot
/// text.
pub(crate) fn validate_fix_structure(fix: &Fix) -> Result<(), EditValidationError> {
    if fix.edits.is_empty() {
        return Err(EditValidationError::Empty);
    }
    let source = fix.edits[0].source;
    if fix.edits.iter().any(|edit| edit.source != source) {
        return Err(EditValidationError::MixedSources);
    }
    for edit in &fix.edits {
        if edit.span.start > edit.span.end {
            return Err(EditValidationError::InvertedRange);
        }
    }
    if edits_conflict(fix.edits.iter().map(|edit| edit.span)) {
        return Err(EditValidationError::Conflict);
    }
    Ok(())
}

/// Whether any pair of ranges overlaps or has an ambiguous insertion order.
pub(crate) fn edits_conflict(ranges: impl IntoIterator<Item = Span>) -> bool {
    // Sort non-empty ranges before insertions at the same offset. A sweep then
    // detects overlaps and ambiguous insertions in O(n log n), even when a
    // file has thousands of independent diagnostics.
    let mut ranges: Vec<Span> = ranges.into_iter().collect();
    ranges.sort_unstable_by_key(|range| (range.start, std::cmp::Reverse(range.end)));

    let mut furthest_non_empty_end = 0usize;
    let mut previous_insertion = None;
    for range in ranges {
        if range.start == range.end {
            if previous_insertion == Some(range.start) || range.start < furthest_non_empty_end {
                return true;
            }
            previous_insertion = Some(range.start);
        } else {
            if range.start < furthest_non_empty_end {
                return true;
            }
            furthest_non_empty_end = furthest_non_empty_end.max(range.end);
        }
    }
    false
}

/// Validate and apply a set of non-overlapping edits to one immutable snapshot.
///
/// All offsets must be UTF-8 character boundaries of `text`. The function
/// returns a fully built replacement string; callers write it atomically or
/// discard it entirely.
pub fn apply_edits(text: &str, edits: &[(Span, &str)]) -> Result<String, EditValidationError> {
    if edits.is_empty() {
        return Err(EditValidationError::Empty);
    }
    for (span, _) in edits {
        if span.start > span.end {
            return Err(EditValidationError::InvertedRange);
        }
        if span.end > text.len() {
            return Err(EditValidationError::OutOfBounds);
        }
        if !text.is_char_boundary(span.start) || !text.is_char_boundary(span.end) {
            return Err(EditValidationError::NotCharBoundary);
        }
    }
    if edits_conflict(edits.iter().map(|(span, _)| *span)) {
        return Err(EditValidationError::Conflict);
    }
    let mut ordered: Vec<usize> = (0..edits.len()).collect();
    ordered.sort_by_key(|index| std::cmp::Reverse(edits[*index].0.start));
    let mut output = String::with_capacity(text.len());
    output.push_str(text);
    for index in ordered {
        let (span, replacement) = edits[index];
        output.replace_range(span.start..span.end, replacement);
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(start: usize, end: usize) -> Span {
        Span {
            start,
            end,
            line: 1,
            column: start + 1,
            end_line: 1,
            end_column: end + 1,
        }
    }

    #[test]
    fn applies_non_overlapping_edits_in_one_snapshot() {
        let text = "if (value = llGetOwner()) { }";
        let start = text.find("value").unwrap();
        let end = text.find(')').unwrap();
        let output =
            apply_edits(text, &[(span(start, start), "("), (span(end, end), ")")]).unwrap();
        assert_eq!(output, "if ((value = llGetOwner())) { }");
    }

    #[test]
    fn preserves_bytes_outside_the_edits() {
        let text = "\u{feff}if (value = 1) {\r\n}\r\n";
        let start = text.find("value").unwrap();
        let output = apply_edits(text, &[(span(start, start + 5), "other")]).unwrap();
        assert_eq!(output, "\u{feff}if (other = 1) {\r\n}\r\n");
    }

    #[test]
    fn rejects_overlap_insertions_and_boundary_errors() {
        assert_eq!(
            apply_edits("abcdef", &[(span(1, 4), "x"), (span(3, 5), "y")]),
            Err(EditValidationError::Conflict)
        );
        assert_eq!(
            apply_edits("abcdef", &[(span(3, 3), "x"), (span(3, 3), "y")]),
            Err(EditValidationError::Conflict)
        );
        assert_eq!(
            apply_edits("abcdef", &[(span(2, 5), "x"), (span(3, 3), "y")]),
            Err(EditValidationError::Conflict)
        );
        assert_eq!(
            apply_edits("abcdef", &[(span(6, 7), "x")]),
            Err(EditValidationError::OutOfBounds)
        );
        assert_eq!(
            apply_edits("é", &[(span(1, 2), "x")]),
            Err(EditValidationError::NotCharBoundary)
        );
        assert_eq!(apply_edits("abcdef", &[]), Err(EditValidationError::Empty));
    }

    #[test]
    fn conflict_sweep_handles_nested_ranges_and_half_open_boundaries() {
        assert!(edits_conflict([span(1, 8), span(2, 4)]));
        assert!(!edits_conflict([span(1, 4), span(4, 7)]));
        assert!(!edits_conflict([span(1, 4), span(4, 4)]));
        assert!(edits_conflict([span(1, 5), span(4, 4)]));
        assert!(edits_conflict([span(3, 3), span(3, 3)]));
    }

    #[test]
    fn structure_requires_one_source_and_no_conflicts() {
        let source = SourceId::new(
            crate::source::AnalysisUnitId::new(crate::source::RunId::new(1), 0),
            0,
        );
        let fix = Fix {
            title: "x".to_owned(),
            safety: FixSafety::Safe,
            edits: vec![FixEdit {
                source,
                span: span(0, 1),
                replacement: "a".to_owned(),
            }],
        };
        assert_eq!(validate_fix_structure(&fix), Ok(()));
        let empty = Fix {
            title: "x".to_owned(),
            safety: FixSafety::Safe,
            edits: Vec::new(),
        };
        assert_eq!(
            validate_fix_structure(&empty),
            Err(EditValidationError::Empty)
        );

        let other = SourceId::new(
            crate::source::AnalysisUnitId::new(crate::source::RunId::new(1), 1),
            0,
        );
        let mixed = Fix {
            title: "x".to_owned(),
            safety: FixSafety::Safe,
            edits: vec![
                FixEdit {
                    source,
                    span: span(0, 1),
                    replacement: "a".to_owned(),
                },
                FixEdit {
                    source: other,
                    span: span(1, 2),
                    replacement: "b".to_owned(),
                },
            ],
        };
        assert_eq!(
            validate_fix_structure(&mixed),
            Err(EditValidationError::MixedSources)
        );
    }

    #[test]
    fn rejects_inverted_ranges_and_preserves_review_required_classification() {
        let source = SourceId::new(
            crate::source::AnalysisUnitId::new(crate::source::RunId::new(1), 0),
            0,
        );
        let inverted = Fix {
            title: "x".to_owned(),
            safety: FixSafety::Safe,
            edits: vec![FixEdit {
                source,
                span: span(3, 1),
                replacement: "a".to_owned(),
            }],
        };
        assert_eq!(
            validate_fix_structure(&inverted),
            Err(EditValidationError::InvertedRange)
        );
        let review = Fix {
            title: "review".to_owned(),
            safety: FixSafety::ReviewRequired,
            edits: vec![FixEdit {
                source,
                span: span(0, 1),
                replacement: "a".to_owned(),
            }],
        };
        assert_eq!(validate_fix_structure(&review), Ok(()));
        assert_eq!(review.safety, FixSafety::ReviewRequired);
    }
}
