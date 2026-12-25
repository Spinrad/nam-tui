//! Reviewed display strings, embedded at compile time.
//!
//! The TSV is parsed once on first access; entries are addressed by
//! `(kind, id)`. No text is generated here.

use std::sync::OnceLock;

#[derive(Clone, Debug)]
struct Row {
    kind: String,
    id: String,
    text: String,
}

static TABLE: OnceLock<Vec<Row>> = OnceLock::new();

fn rows() -> &'static [Row] {
    TABLE.get_or_init(|| {
        let mut lines = include_str!("strings.tsv").lines();
        let header = lines.next().unwrap_or_default();
        assert_eq!(header, "kind\tid\ttext", "unexpected strings header");
        lines
            .filter(|line| !line.is_empty())
            .map(|line| {
                let mut fields = line.splitn(3, '\t');
                Row {
                    kind: fields.next().unwrap_or_default().to_string(),
                    id: fields.next().unwrap_or_default().to_string(),
                    text: fields.next().unwrap_or_default().to_string(),
                }
            })
            .collect()
    })
}

/// Look up a reviewed string. Returns `None` for an unknown row.
pub fn text(kind: &str, id: &str) -> Option<&'static str> {
    rows()
        .iter()
        .find(|row| row.kind == kind && row.id == id)
        .map(|row| row.text.as_str())
}

/// All ids present for a kind.
#[cfg(test)]
pub fn ids(kind: &str) -> Vec<&'static str> {
    rows()
        .iter()
        .filter(|row| row.kind == kind)
        .map(|row| row.id.as_str())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::rules;
    use crate::system::{Status, SystemCheck};

    #[test]
    fn every_rule_has_a_label_and_every_section_a_name() {
        for id in rules::RULE_IDS {
            assert!(text("label", id).is_some(), "missing label {id}");
        }
        for section in rules::SECTION_IDS {
            assert!(
                text("section", section).is_some(),
                "missing section {section}"
            );
        }
        for status in [
            Status::Ok,
            Status::Info,
            Status::Hint,
            Status::Warn,
            Status::Fail,
            Status::Unknown,
        ] {
            assert!(
                text("status", status.as_str()).is_some(),
                "missing status {}",
                status.as_str()
            );
        }
    }

    #[test]
    fn every_emitted_recommendation_has_a_row() {
        for check in rules::sample_checks() {
            if let Some(id) = check.recommendation_id {
                assert!(
                    text("recommendation", id).is_some(),
                    "missing recommendation {id}"
                );
            }
        }
    }

    #[test]
    fn every_recommendation_row_is_emitted_by_a_sample() {
        let mut emitted = std::collections::HashSet::new();
        for check in rules::sample_checks() {
            if let Some(id) = check.recommendation_id {
                emitted.insert(id);
            }
        }
        for id in ids("recommendation") {
            assert!(emitted.contains(id), "orphan recommendation {id}");
        }
    }

    #[test]
    fn header_and_row_shape_are_valid() {
        let raw = include_str!("strings.tsv");
        assert!(raw.starts_with("kind\tid\ttext\n"));
        for line in raw.lines().skip(1) {
            assert_eq!(line.matches('\t').count(), 2, "bad row: {line}");
        }
    }

    #[test]
    fn recommendation_ids_in_checks_belong_to_the_table() {
        let checks: Vec<SystemCheck> = rules::sample_checks();
        assert!(checks.iter().any(|check| check.recommendation_id.is_some()));
    }

    #[test]
    fn clock_source_strings_are_present() {
        assert_eq!(text("label", "kernel.clocksource"), Some("Clock source"));
        assert_eq!(
            text("recommendation", "clocksource.slow"),
            Some(
                "Reading the clock is slow on this source (hundreds of nanoseconds or more, against tens on tsc), so the timings of --metrics, --trace and --bench come out longer than the processing really takes. The kernel may have set the TSC aside at boot: dmesg | grep -i clocksource says why."
            )
        );
    }
}
