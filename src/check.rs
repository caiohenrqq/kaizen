pub(crate) mod skills;

use crate::date::{parse_day, today};
use std::ffi::OsStr;
use std::fs;
use std::path::Path;

pub(crate) const RULES: &str = "rules/AGENTS.md";
pub(crate) const MAX_LINES: usize = 150;
pub(crate) const SECTIONS: [&str; 3] = ["## Core", "## Profile", "## Rules"];

pub(crate) fn run(path: &OsStr) -> Result<(), String> {
    let path = Path::new(path);
    validate_file(path, &read(path)?)
}

pub(crate) fn run_core(base: &str) -> Result<(), String> {
    let path = Path::new(RULES);
    let contents = read(path)?;
    validate_file(path, &contents)?;
    core_unchanged(&crate::git::rules(base)?, &contents)
}

pub(crate) fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path)
        .map_err(|error| format!("{}: cannot read rules: {error}", path.display()))
}

pub(crate) fn validate_file(path: &Path, contents: &str) -> Result<(), String> {
    validate_with_warnings(contents, today()?, |line, id| {
        eprintln!(
            "{}:{line}: warning: Core rule {id} is past its review date",
            path.display()
        );
    })
    .map_err(|error| format!("{}:{error}", path.display()))
}

pub(crate) fn core_unchanged(base: &str, current: &str) -> Result<(), String> {
    fn core(contents: &str) -> Result<&str, String> {
        let mut offset = 0;
        let mut start = None;
        for line in contents.split_inclusive('\n') {
            if line.trim_end() == SECTIONS[0] {
                start = Some(offset);
            }
            if line.trim_end() == SECTIONS[1] {
                return start
                    .map(|start| &contents[start..offset])
                    .ok_or_else(|| "missing Core heading before Profile".into());
            }
            offset += line.len();
        }
        Err("missing Profile heading after Core".into())
    }

    if core(base)? == core(current)? {
        Ok(())
    } else {
        Err(format!("{RULES}: only the owner may change Core"))
    }
}

fn validate_with_warnings(
    contents: &str,
    today: u64,
    mut warn: impl FnMut(usize, &str),
) -> Result<(), String> {
    if contents.lines().count() > MAX_LINES {
        return Err(format!("{}: more than {MAX_LINES} lines", MAX_LINES + 1));
    }

    let mut sections = SECTIONS.into_iter().peekable();
    // The line cap bounds the size of this list.
    let mut ids = Vec::new();
    let mut description_words = 0;
    for (index, line) in contents.lines().enumerate() {
        let line_number = index + 1;
        let line = line.trim_end();
        if line.is_empty() {
            description_words = 0;
            continue;
        }
        if line.starts_with("## ") {
            if sections.next() != Some(line) {
                return Err(format!(
                    "{line_number}: expected Core, Profile, and Rules in order"
                ));
            }
            description_words = 0;
            continue;
        }
        let in_preamble = sections.peek() == Some(&SECTIONS[0]);
        if in_preamble && line.starts_with("- ") {
            return Err(format!(
                "{line_number}: place rules under a section heading"
            ));
        }
        if let Some(description) = line.strip_prefix("> ").or(in_preamble.then_some(line)) {
            check_sentences(description, &mut description_words, 25, "description")
                .map_err(at_line(line_number))?;
        } else {
            description_words = 0;
            let (id, review) = check_rule(line, false).map_err(at_line(line_number))?;
            if review < today {
                if sections.peek() != Some(&SECTIONS[1]) {
                    return Err(format!("{line_number}: review-by date is in the past"));
                }
                warn(line_number, id);
            }
            if ids.contains(&id) {
                return Err(format!("{line_number}: duplicate rule ID {id}"));
            }
            ids.push(id);
        }
    }
    if let Some(section) = sections.next() {
        return Err(format!(
            "{}: missing {section} heading",
            contents.lines().count() + 1
        ));
    }
    Ok(())
}

fn at_line(line: usize) -> impl FnOnce(String) -> String {
    move |error| format!("{line}: {error}")
}

pub(crate) fn validate_probation(line: &str) -> Result<&str, String> {
    check_rule(line, true).map(|(id, _)| id)
}

pub(crate) fn check_rule(line: &str, probation: bool) -> Result<(&str, u64), String> {
    let mut fields = rule_fields(line)
        .map(|fields| fields.map(str::trim))
        .ok_or("expected a rule bullet (- ID | status | YYYY-MM-DD | instruction)")?;
    let id = fields
        .next()
        .filter(|id| valid_id(id))
        .ok_or("missing or invalid rule ID (expected CATEGORY-000)")?;
    match fields.next() {
        Some("probation") if probation => {}
        _ if probation => return Err("expected probation status in rules/probation.md".into()),
        Some("active" | "trial") => {}
        Some("probation") => return Err("move probation rules to rules/probation.md".into()),
        _ => return Err("missing or unknown status (expected active or trial)".into()),
    }
    let date = fields
        .next()
        .and_then(parse_day)
        .ok_or("missing or invalid review-by date (expected YYYY-MM-DD)")?;
    let instruction = fields
        .next()
        .filter(|text| !text.is_empty())
        .ok_or("missing rule instruction")?;
    let mut words = 0;
    check_sentences(instruction, &mut words, 20, "instruction")?;
    Ok((id, date))
}

pub(crate) fn rule_fields(line: &str) -> Option<impl Iterator<Item = &str>> {
    Some(line.strip_prefix("- ")?.splitn(4, " | "))
}

pub(crate) fn valid_id(id: &str) -> bool {
    let Some((category, number)) = id.split_once('-') else {
        return false;
    };
    !category.is_empty()
        && category.bytes().all(|byte| byte.is_ascii_uppercase())
        && number.len() == 3
        && number.bytes().all(|byte| byte.is_ascii_digit())
}

fn check_sentences(text: &str, words: &mut usize, limit: usize, kind: &str) -> Result<(), String> {
    for word in text.split_whitespace() {
        *words += 1;
        if *words > limit {
            return Err(format!("{kind} sentence exceeds {limit} words"));
        }
        let word = word.trim_end_matches(['"', '\'', ')', ']', '*', '_', '`', '”', '’']);
        if word.ends_with(['.', '!', '?']) && !matches!(word, "e.g." | "i.e.") {
            *words = 0;
        }
    }
    Ok(())
}

pub(crate) struct Rule<'a> {
    pub before: &'a str,
    pub line: &'a str,
    pub after: &'a str,
}

pub(crate) fn rule<'a>(contents: &'a str, id: &str) -> Option<Rule<'a>> {
    let mut offset = 0;
    for line in contents.split_inclusive('\n') {
        let end = offset + line.len();
        if rule_id(line) == Some(id) {
            return Some(Rule {
                before: &contents[..offset],
                line,
                after: &contents[end..],
            });
        }
        offset = end;
    }
    None
}

pub(crate) fn rule_id(line: &str) -> Option<&str> {
    rule_fields(line)?.next().map(str::trim)
}

pub(crate) fn section(before: &str) -> Option<&str> {
    before
        .lines()
        .rfind(|line| line.starts_with("## "))
        .map(str::trim_end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate(contents: &str, today: u64) -> Result<(), String> {
        validate_with_warnings(contents, today, |_, _| {})
    }

    const HEADINGS: &str = "## Core\n## Profile\n## Rules\n";
    const RULE: &str = "- CODE-001 | active | 2026-12-04 | Use the existing type.";

    fn today() -> u64 {
        parse_day("2026-12-04").unwrap()
    }

    #[test]
    fn accepts_active_and_trial_rules() {
        let rules = format!(
            "{HEADINGS}{RULE}\n- CODE-002 | trial | 2026-12-05 | Use the existing helper.\n"
        );
        assert_eq!(validate(&rules, today()), Ok(()));
    }

    #[test]
    fn rejects_missing_malformed_and_duplicate_ids() {
        for id in ["", "code-001", "CODE-01", "CODE-00A", "-001"] {
            let rules = format!("{HEADINGS}{}", RULE.replace("CODE-001", id));
            assert!(
                validate(&rules, today())
                    .unwrap_err()
                    .starts_with("4: missing or invalid rule ID")
            );
        }
        let rules = format!("## Core\n{RULE}\n## Profile\n## Rules\n{RULE}");
        assert_eq!(
            validate(&rules, today()),
            Err("5: duplicate rule ID CODE-001".into())
        );
    }

    #[test]
    fn rejects_unknown_statuses_and_probation_in_the_shared_file() {
        for status in ["", "disabled"] {
            let rules = format!("{HEADINGS}{}", RULE.replace("active", status));
            assert!(
                validate(&rules, today())
                    .unwrap_err()
                    .contains("unknown status")
            );
        }
        let rules = format!("{HEADINGS}{}", RULE.replace("active", "probation"));
        assert!(
            validate(&rules, today())
                .unwrap_err()
                .contains("rules/probation.md")
        );
    }

    #[test]
    fn rejects_missing_malformed_and_past_review_dates() {
        for date in [
            "",
            "2026-12-4",
            "2026-02-29",
            "2026-04-31",
            "2026-13-01",
            "2026-00-01",
            "2026-12-00",
            "+027-01-01",
            "0000-01-01",
        ] {
            let rules = format!("{HEADINGS}{}", RULE.replace("2026-12-04", date));
            assert!(
                validate(&rules, today())
                    .unwrap_err()
                    .contains("missing or invalid review-by date")
            );
        }
        let rules = format!("{HEADINGS}{}", RULE.replace("2026-12-04", "2026-12-03"));
        assert_eq!(
            validate(&rules, today()),
            Err("4: review-by date is in the past".into())
        );
    }

    #[test]
    fn uses_gregorian_dates() {
        assert!(parse_day("1900-02-29").is_none());
        assert_eq!(
            parse_day("2000-02-29").map(|day| day + 1),
            parse_day("2000-03-01")
        );
        assert_eq!(
            parse_day("2027-01-01"),
            parse_day("2026-12-31").map(|day| day + 1)
        );
    }

    #[test]
    fn requires_headings_in_order_and_rule_text() {
        assert!(
            validate("## Core\n## Profile\n", today())
                .unwrap_err()
                .contains("missing ## Rules")
        );
        assert!(
            validate("## Rules\n", today())
                .unwrap_err()
                .contains("in order")
        );
        let rules = format!("{HEADINGS}- CODE-001 | active | 2026-12-04");
        assert_eq!(
            validate(&rules, today()),
            Err("4: missing rule instruction".into())
        );
        let rules = format!("{HEADINGS}Use the existing type.");
        assert!(
            validate(&rules, today())
                .unwrap_err()
                .contains("expected a rule bullet")
        );
    }

    #[test]
    fn enforces_the_line_cap() {
        let rules = format!("{HEADINGS}{}", "\n".repeat(147));
        assert_eq!(validate(&rules, today()), Ok(()));
        assert_eq!(
            validate(&(rules + "\n"), today()),
            Err("151: more than 150 lines".into())
        );
    }

    #[test]
    fn limits_words_per_instruction_and_description_sentence() {
        let words = "word ".repeat(19);
        let rules = format!("{HEADINGS}- CODE-001 | active | 2026-12-04 | {words}end. {words}end!");
        assert_eq!(validate(&rules, today()), Ok(()));
        assert_eq!(
            validate(&(rules + " " + &words + "one extra"), today()),
            Err("4: instruction sentence exceeds 20 words".into())
        );

        let words = "word ".repeat(24);
        let description = format!("{HEADINGS}> {words}end.");
        assert_eq!(validate(&description, today()), Ok(()));
        assert_eq!(
            validate(&(description + " " + &words + "e.g. extra"), today()),
            Err("4: description sentence exceeds 25 words".into())
        );
        let wrapped = format!("{HEADINGS}> {words}one\n> extra.");
        assert_eq!(
            validate(&wrapped, today()),
            Err("5: description sentence exceeds 25 words".into())
        );
    }
}
