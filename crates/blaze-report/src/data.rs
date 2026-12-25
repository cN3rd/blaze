//! Strict typed decoding for reports and their validated source edits.

use serde::Deserialize;

use crate::{Blocks, Fact, Fix, PatchEdit, Report, Severity, Text, WitnessChain};

impl<'de> Deserialize<'de> for Fix {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RawFix {
            note: Option<Text>,
            lines: Vec<String>,
            #[serde(default)]
            patches: Vec<PatchEdit>,
        }

        let raw = RawFix::deserialize(decoder)?;
        PatchEdit::validate_group(&raw.patches).map_err(serde::de::Error::custom)?;
        Ok(Self { note: raw.note, lines: raw.lines, patches: raw.patches })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawReport {
    at: Option<Text>,
    log: Option<String>,
    rule: Option<String>,
    facts: Vec<Fact>,
    fixes: Vec<Fix>,
    blocks: Option<Blocks>,
    causes: Vec<RawReport>,
    witness: Option<WitnessChain>,
    headline: Text,
    severity: Severity,
}

impl RawReport {
    fn into_report(self) -> Report {
        Report {
            at: self.at,
            log: self.log,
            rule: self.rule,
            facts: self.facts,
            fixes: self.fixes,
            blocks: self.blocks,
            causes: self.causes.into_iter().map(Self::into_report).collect(),
            witness: self.witness,
            headline: self.headline,
            severity: self.severity,
        }
    }
}

impl<'de> Deserialize<'de> for Report {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        const MAX_CAUSE_DEPTH: usize = 32;
        let raw = RawReport::deserialize(decoder)?;
        let mut pending = vec![(&raw, 1usize)];
        while let Some((report, depth)) = pending.pop() {
            if depth > MAX_CAUSE_DEPTH {
                let path = "causes[0]".repeat(MAX_CAUSE_DEPTH);
                return Err(serde::de::Error::custom(
                    format!("{path}: cause nesting exceeds the report depth limit"),
                ));
            }
            pending.extend(report.causes.iter().map(|cause| (cause, depth + 1)));
        }
        Ok(raw.into_report())
    }
}
