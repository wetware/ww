//! Presentation of compiler-owned Glia diagnostic evidence.
//!
//! This crate consumes the borrowed observations exposed by
//! [`glia_frontend::diagnostic`] and renders them as bounded human or
//! machine-readable bytes. It never inspects a solver graph, repeats
//! inference or invents evidence that the observation did not retain.
//!
//! The JSON shape and report codes are provisional. See
//! `doc/glia/diagnostics.md` for the current contract and integration boundary.

mod prepare;
mod render;
mod source;

use glia_frontend::{
    diagnostic::{Observation, Stage},
    types::Origin,
};

/// Provisional machine-readable schema identifier.
pub const SCHEMA: &str = "glia.diagnostic.v0";

/// Source text for one compiler revision. A span is never applied to source
/// with another revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source<'a> {
    pub revision: u32,
    pub text: &'a str,
}

impl<'a> Source<'a> {
    pub fn new(revision: u32, text: &'a str) -> Self {
        Self { revision, text }
    }
}

/// One failure or interruption to present.
pub enum Report<'a> {
    /// A failure retained by a frontend stage.
    Compiler(Observation<'a>),
    /// An operation interrupted before completion. The caller supplies only
    /// the stage and source site it actually knows.
    Interrupted {
        stage: Option<Stage>,
        primary: Option<Origin>,
    },
}

impl<'a> From<Observation<'a>> for Report<'a> {
    fn from(observation: Observation<'a>) -> Self {
        Self::Compiler(observation)
    }
}

/// Hard bounds for source scanning, excerpts and rendered bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Total rendered bytes. The default matches the driver's diagnostic cap.
    pub max_output_bytes: usize,
    /// Source larger than this is not scanned for excerpts.
    pub max_source_bytes: usize,
    /// Cumulative source bytes scanned while preparing one report.
    pub max_scan_bytes: usize,
    /// Lines shown for one span. Zero is treated as one.
    pub max_excerpt_lines: usize,
    /// Display columns shown for one source line. Zero is treated as eight.
    pub max_excerpt_columns: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_output_bytes: 16 * 1024,
            max_source_bytes: 1 << 20,
            max_scan_bytes: 8 << 20,
            max_excerpt_lines: 3,
            max_excerpt_columns: 120,
        }
    }
}

/// Rendered bytes and whether the output limit replaced the full report.
#[derive(Debug, PartialEq, Eq)]
pub struct Rendered {
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

/// The output limit cannot hold even a bounded truncation marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitError;

impl std::fmt::Display for LimitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("output limit is too small for a diagnostic")
    }
}

impl std::error::Error for LimitError {}

/// Human presentation detail. Brief is the default; Detailed retains the
/// complete bounded evidence that structured output also carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HumanDetail {
    Brief,
    Detailed,
}

/// Render a bounded human-readable diagnostic. The default is the brief
/// progressive-disclosure presentation.
///
/// The caller owns delivery. Diagnostics belong on stderr; binary
/// compilation output on stdout is never mixed with them.
pub fn human(
    report: &Report<'_>,
    sources: &[Source<'_>],
    limits: Limits,
) -> Result<Rendered, LimitError> {
    human_with(report, sources, limits, HumanDetail::Brief)
}

/// Render a bounded detailed human-readable diagnostic with all retained
/// bounded evidence.
pub fn human_detailed(
    report: &Report<'_>,
    sources: &[Source<'_>],
    limits: Limits,
) -> Result<Rendered, LimitError> {
    human_with(report, sources, limits, HumanDetail::Detailed)
}

/// Render a bounded human-readable diagnostic at the selected detail level.
pub fn human_with(
    report: &Report<'_>,
    sources: &[Source<'_>],
    limits: Limits,
    detail: HumanDetail,
) -> Result<Rendered, LimitError> {
    let prepared = prepare::prepare(report, sources, &limits);
    render::human(&prepared, limits, detail)
}

/// Render a bounded JSON diagnostic with schema [`SCHEMA`].
pub fn json(
    report: &Report<'_>,
    sources: &[Source<'_>],
    limits: Limits,
) -> Result<Rendered, LimitError> {
    let prepared = prepare::prepare(report, sources, &limits);
    render::json(&prepared, limits)
}

/// Render a bounded human-readable diagnostic for one compiler observation.
pub fn human_observation(
    observation: Observation<'_>,
    sources: &[Source<'_>],
    limits: Limits,
) -> Result<Rendered, LimitError> {
    human(&Report::Compiler(observation), sources, limits)
}

/// Render a bounded detailed human-readable diagnostic for one compiler observation.
pub fn human_detailed_observation(
    observation: Observation<'_>,
    sources: &[Source<'_>],
    limits: Limits,
) -> Result<Rendered, LimitError> {
    human_detailed(&Report::Compiler(observation), sources, limits)
}

/// Render a bounded JSON diagnostic for one compiler observation.
pub fn json_observation(
    observation: Observation<'_>,
    sources: &[Source<'_>],
    limits: Limits,
) -> Result<Rendered, LimitError> {
    json(&Report::Compiler(observation), sources, limits)
}

/// Display geometry shared by diagnostic presentation and callers that
/// render Glia text. Header coordinates remain Unicode scalar values;
/// display columns use extended grapheme clusters and Unicode display width.
pub mod geometry {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;

    /// Tab stops use fixed four-column advances.
    pub const TAB_WIDTH: usize = 4;

    /// Columns advanced by a tab starting at `column`.
    pub fn tab_advance(column: usize) -> usize {
        TAB_WIDTH - (column % TAB_WIDTH)
    }

    /// Display columns occupied by one extended grapheme cluster. Tabs expand
    /// to the next stop; combining marks and emoji clusters stay atomic.
    pub fn grapheme_width(grapheme: &str, column: usize) -> usize {
        if grapheme == "\t" {
            tab_advance(column)
        } else {
            UnicodeWidthStr::width(grapheme)
        }
    }

    /// Display columns occupied by text starting at column zero.
    pub fn text_width(text: &str) -> usize {
        let mut column = 0;
        for grapheme in text.graphemes(true) {
            column += grapheme_width(grapheme, column);
        }
        column
    }
}
