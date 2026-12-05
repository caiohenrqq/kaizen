use crate::install::{MANIFEST, SKILLS, local_skills, manifest_pins, pin_name};
use std::{fs, path::Path, str::Lines};

pub(crate) fn run() -> Result<(), String> {
    let manifest = Path::new(MANIFEST);
    let contents = read(manifest)?;
    let pins = manifest_pins(manifest, &contents)
        .map(|pin| pin.map(|pin| pin_name(pin.path)))
        .collect::<Result<Vec<_>, _>>()?;

    let dir = Path::new(SKILLS);
    let mut names = local_skills(dir)?;
    names.sort();
    for name in names {
        let file = dir.join(&name).join("SKILL.md");
        validate(&read(&file)?, &name.to_string_lossy(), &pins)
            .map_err(|error| format!("{}: {error}", file.display()))?;
    }
    Ok(())
}

pub(crate) fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
}

fn validate(contents: &str, directory: &str, pins: &[&str]) -> Result<(), String> {
    let (name, description, body) = frontmatter(contents)?;
    if name != directory {
        return Err(format!("name must match skill directory {directory}"));
    }
    if pins.contains(&name) {
        return Err(format!("name {name} is also pinned in {MANIFEST}"));
    }
    limit("description", description.split_whitespace().count(), 40)?;
    limit("body", body.flat_map(str::split_whitespace).count(), 400)
}

pub(crate) fn frontmatter(contents: &str) -> Result<(&str, &str, Lines<'_>), String> {
    let mut lines = contents.lines();
    if lines.next() != Some("---") {
        return Err("missing opening frontmatter delimiter".into());
    }
    let mut name = None;
    let mut description = None;
    loop {
        let line = lines
            .next()
            .ok_or("missing closing frontmatter delimiter")?;
        if line == "---" {
            break;
        }
        let (key, value) = line
            .split_once(": ")
            .ok_or("expected a single-line field")?;
        let field = match key {
            "name" => &mut name,
            "description" => &mut description,
            _ if !key.starts_with(char::is_whitespace) => continue,
            _ => return Err("expected a single-line field".into()),
        };
        let value = scalar(value.trim()).ok_or("expected a single-line field value")?;
        if field.replace(value).is_some() {
            return Err(format!("duplicate frontmatter field {key}"));
        }
    }
    let name = name.ok_or("missing name")?;
    let description = description.ok_or("missing description")?;
    Ok((name, description, lines))
}

fn scalar(value: &str) -> Option<&str> {
    let value = match value.chars().next()? {
        quote @ ('\'' | '"') => {
            let unquoted = value.strip_prefix(quote)?.strip_suffix(quote)?;
            if unquoted.contains(quote) || (quote == '"' && unquoted.contains('\\')) {
                return None;
            }
            unquoted
        }
        '|' | '>' | '[' | '{' | '&' | '*' | '!' | '#' => return None,
        _ if value.contains(": ") || value.contains(" #") => return None,
        _ => value,
    };
    (!value.trim().is_empty()).then_some(value)
}

fn limit(field: &str, words: usize, cap: usize) -> Result<(), String> {
    if words >= cap {
        return Err(format!(
            "{field} has {words} words, expected fewer than {cap}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::validate;

    #[test]
    fn enforces_exclusive_limits_and_omits_frontmatter_from_body() {
        let description = "word ".repeat(39);
        let body = "line\n".repeat(399);
        let contents = format!(
            "---\r\nname: demo\r\ndescription: \"{description}\"\r\nmetadata: {}\r\n---\r\n{body}",
            "extra ".repeat(400)
        );
        assert_eq!(validate(&contents, "demo", &[]), Ok(()));
        assert_eq!(
            validate(
                &contents.replace(&description, &(description.clone() + "word")),
                "demo",
                &[]
            ),
            Err("description has 40 words, expected fewer than 40".into())
        );
        assert_eq!(
            validate(&(contents + "line"), "demo", &[]),
            Err("body has 400 words, expected fewer than 400".into())
        );
    }

    #[test]
    fn rejects_missing_duplicate_and_multiline_descriptions() {
        for fields in [
            "",
            "description: |\n  text",
            "description: a\ndescription: b",
        ] {
            let contents = format!("---\nname: demo\n{fields}\n---\nBody");
            assert!(validate(&contents, "demo", &[]).is_err());
        }
    }

    #[test]
    fn rejects_directory_mismatches_and_pinned_names() {
        let contents = "---\nname: demo\ndescription: Use for a demo.\n---\nBody";
        assert_eq!(
            validate(contents, "other", &[]),
            Err("name must match skill directory other".into())
        );
        assert_eq!(validate(contents, "demo", &["other"]), Ok(()));
        assert_eq!(
            validate(contents, "demo", &["demo"]),
            Err("name demo is also pinned in skills/upstream.txt".into())
        );
    }
}
