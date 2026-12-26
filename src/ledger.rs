use crate::{check, date};
use std::fmt::Write;

pub(crate) const PATH: &str = "retro/ledger.tsv";
pub(crate) const EVAL_WORSE: &str = "eval_worse";
const HEADER: &str = "date\thash\tverdict\trule_id\tsummary";

pub(crate) struct Row<'a> {
    pub day: u64,
    pub hash: &'a str,
    pub verdict: &'a str,
    pub rule: &'a str,
    pub summary: &'a str,
}

impl<'a> Row<'a> {
    pub fn parse(line: &'a str) -> Result<Option<Self>, String> {
        if line.is_empty() || line == HEADER {
            return Ok(None);
        }
        let [day, hash, verdict, rule, summary] = line.split('\t').collect::<Vec<_>>()[..] else {
            return Err("expected five ledger columns".into());
        };
        let day = date::parse_day(day).ok_or("invalid ledger date")?;
        if hash.is_empty() || verdict.is_empty() || (!rule.is_empty() && !check::valid_id(rule)) {
            return Err("invalid ledger hash, verdict, or rule ID".into());
        }
        Ok(Some(Self {
            day,
            hash,
            verdict,
            rule,
            summary,
        }))
    }

    pub fn is_tagged_event(&self) -> bool {
        !self.rule.is_empty()
            && !self.verdict.starts_with("mined_")
            && !matches!(
                self.verdict,
                "kept"
                    | "reverted"
                    | "not_enough_data"
                    | "inconclusive"
                    | "not_measured"
                    | "expired"
                    | EVAL_WORSE
            )
    }

    pub fn append(&self, contents: &mut String) -> Result<(), String> {
        if contents.is_empty() {
            contents.push_str(HEADER);
        }
        if !contents.ends_with('\n') {
            contents.push('\n');
        }
        writeln!(
            contents,
            "{}\t{}\t{}\t{}\t{}",
            date::iso_date(self.day),
            self.hash,
            self.verdict,
            self.rule,
            self.summary
        )
        .map_err(|error| format!("cannot format ledger row: {error}"))
    }
}
