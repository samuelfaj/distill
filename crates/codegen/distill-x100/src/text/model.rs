// Modified for Distill by Samuel Fajreldines, 2026.
//! Shared shapes for the lint port: blocks, hits and the report JSON.

use serde::Serialize;
use serde::ser::Serializer;

/// A number that prints the way `JSON.stringify` prints a JavaScript number:
/// an integer value has no `.0`.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Num(pub f64);

impl Serialize for Num {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let value = self.0;
        if value.is_finite() && value.fract() == 0.0 && value.abs() < 1e21 {
            serializer.serialize_i64(value as i64)
        } else {
            serializer.serialize_f64(value)
        }
    }
}

impl From<f64> for Num {
    fn from(value: f64) -> Self {
        Num(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockType {
    Heading,
    Paragraph,
    ListItem,
    Quote,
    TableRow,
    String,
}

#[derive(Clone, Debug)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

#[derive(Clone, Debug)]
pub enum Locate {
    Fixed(usize),
    Lines(Vec<(usize, usize)>),
    Ratio(Vec<(usize, usize)>, f64),
}

impl Locate {
    pub fn at(&self, index: usize) -> usize {
        match self {
            Locate::Fixed(line) => *line,
            Locate::Lines(starts) => locate_in(starts, index),
            Locate::Ratio(starts, ratio) => locate_in(starts, (index as f64 * ratio) as usize),
        }
    }
}

fn locate_in(starts: &[(usize, usize)], index: usize) -> usize {
    let mut found = starts.first().map_or(1, |(_, no)| *no);
    for (offset, no) in starts {
        if *offset > index {
            break;
        }
        found = *no;
    }
    found
}

#[derive(Clone, Debug)]
pub struct Block {
    pub kind: BlockType,
    pub line: usize,
    pub level: usize,
    pub bold_label: bool,
    pub raw: String,
    pub text: String,
    pub bold_count: usize,
    pub spans: Vec<Span>,
    pub locate: Locate,
    pub key: Option<String>,
    pub has_code: bool,
}

impl Block {
    pub fn locate(&self, index: usize) -> usize {
        self.locate.at(index)
    }

    pub fn is_prose(&self) -> bool {
        matches!(
            self.kind,
            BlockType::Paragraph
                | BlockType::ListItem
                | BlockType::Quote
                | BlockType::TableRow
                | BlockType::String
        )
    }
}

/// One match a rule reports. `quote` and `line` are set by document-scope rules.
#[derive(Clone, Debug)]
pub struct Hit {
    pub index: usize,
    pub length: usize,
    pub text: String,
    pub weight: Option<f64>,
    pub note: Option<String>,
    pub quote: Option<String>,
    pub line: Option<usize>,
}

impl Hit {
    pub fn new(index: usize, length: usize, text: impl Into<String>) -> Self {
        Self {
            index,
            length,
            text: text.into(),
            weight: None,
            note: None,
            quote: None,
            line: None,
        }
    }

    pub fn weighted(index: usize, length: usize, text: impl Into<String>, weight: f64) -> Self {
        Self {
            weight: Some(weight),
            ..Self::new(index, length, text)
        }
    }
}

#[derive(Serialize)]
pub struct Metrics {
    pub words: Num,
    pub sentences: Num,
    #[serde(rename = "meanSentence")]
    pub mean_sentence: Num,
    #[serde(rename = "stdevSentence")]
    pub stdev_sentence: Num,
    pub burstiness: Num,
    pub grade: Option<Num>,
    pub ease: Option<Num>,
}

#[derive(Serialize)]
pub struct Scores {
    pub slop: Num,
    #[serde(rename = "slopBand")]
    pub slop_band: String,
    pub clarity: Num,
    #[serde(rename = "clarityBand")]
    pub clarity_band: String,
}

#[derive(Serialize)]
pub struct Totals {
    #[serde(rename = "slopWeight")]
    pub slop_weight: Num,
    #[serde(rename = "clarityWeight")]
    pub clarity_weight: Num,
    pub findings: Num,
}

#[derive(Serialize)]
pub struct RuleCount {
    pub rule: String,
    pub kind: String,
    pub count: Num,
    pub weight: Num,
}

#[derive(Serialize)]
pub struct Finding {
    pub rule: String,
    pub kind: String,
    pub group: String,
    pub line: Num,
    pub quote: String,
    pub weight: Num,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shown: Option<String>,
    #[serde(rename = "match", skip_serializing_if = "Option::is_none")]
    pub matched: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

#[derive(Serialize)]
pub struct Worst {
    pub line: Num,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub weight: Num,
    pub rules: Vec<String>,
}

#[derive(Serialize)]
pub struct GuessedUi {
    pub longest: Num,
}

#[derive(Serialize)]
pub struct Report {
    pub file: Option<String>,
    pub format: String,
    pub profile: String,
    #[serde(rename = "profileInferred")]
    pub profile_inferred: bool,
    pub level: String,
    pub english: bool,
    #[serde(rename = "leftOut")]
    pub left_out: Num,
    pub metrics: Metrics,
    pub scores: Scores,
    pub totals: Totals,
    #[serde(rename = "byRule")]
    pub by_rule: Vec<RuleCount>,
    pub findings: Vec<Finding>,
    pub worst: Vec<Worst>,
    #[serde(rename = "sourceKind")]
    pub source_kind: Option<String>,
    #[serde(rename = "guessedUi")]
    pub guessed_ui: Option<GuessedUi>,
}
